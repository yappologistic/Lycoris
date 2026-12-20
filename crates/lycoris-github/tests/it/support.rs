//! Shared helpers: a client over one fixture scenario, and the end-of-scenario check.

use std::sync::Arc;

use lycoris_github::{Client, Host, ReplayTransport, Secret};

/// The token every replayed client sends. Tests assert it never shows up in `Debug` output.
pub(crate) const TOKEN: &str = "gho_TESTtokenThatMustNeverBePrinted";

/// A github.com client whose transport serves the named fixture.
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a missing fixture should fail the test loudly"
)]
pub(crate) fn client(fixture: &str) -> (Client, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::fixture(fixture).expect("fixture loads"));
    let host = Host::new("github.com").unwrap();
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    (client, replay)
}

/// Asserts the scenario ran exactly as recorded: every exchange served, no stray request.
pub(crate) fn assert_finished(replay: &ReplayTransport) {
    assert_eq!(
        replay.unmatched(),
        Vec::<String>::new(),
        "requests without a recording"
    );
    assert_eq!(
        replay.unused(),
        Vec::<String>::new(),
        "recorded exchanges never requested"
    );
}

/// Drives a future to completion on the test thread.
pub(crate) fn run<F: Future>(future: F) -> F::Output {
    futures::executor::block_on(future)
}

/// A transport that holds every request until [`Held::release`] answers the whole batch from
/// the scenario at once: each release is one round trip, and the batch is what was in flight
/// together. With [`Held::waves`] it shows which requests a client sends concurrently.
pub(crate) struct Held {
    replay: Arc<ReplayTransport>,
    #[expect(
        clippy::type_complexity,
        reason = "a test transport's queue: each held request with its answer channel"
    )]
    pending: parking_lot::Mutex<
        Vec<(
            lycoris_github::Request,
            futures::channel::oneshot::Sender<
                Result<lycoris_github::Response, lycoris_github::TransportError>,
            >,
        )>,
    >,
}

impl Held {
    /// A github.com client over the named fixture, with every request held.
    #[expect(
        clippy::expect_used,
        reason = "a missing fixture should fail the test loudly"
    )]
    pub(crate) fn client(fixture: &str) -> (Client, Arc<Held>) {
        let replay = Arc::new(ReplayTransport::fixture(fixture).expect("fixture loads"));
        Held::over(replay)
    }

    /// A github.com client over `replay`, with every request held.
    #[expect(clippy::unwrap_used, reason = "a valid host")]
    pub(crate) fn over(replay: Arc<ReplayTransport>) -> (Client, Arc<Held>) {
        let held = Arc::new(Held {
            replay,
            pending: parking_lot::Mutex::new(Vec::new()),
        });
        let host = Host::new("github.com").unwrap();
        let client = Client::new(host, Secret::new(TOKEN.to_owned()), held.clone());
        (client, held)
    }

    /// The scenario behind the transport.
    pub(crate) fn replay(&self) -> &ReplayTransport {
        &self.replay
    }

    /// The held requests' operation names (GraphQL) or paths (REST), in the order sent.
    pub(crate) fn in_flight(&self) -> Vec<String> {
        self.pending
            .lock()
            .iter()
            .map(|(request, _)| {
                serde_json::from_slice::<serde_json::Value>(request.body_bytes())
                    .ok()
                    .and_then(|body| body.get("operationName")?.as_str().map(str::to_owned))
                    .unwrap_or_else(|| request.url().path().to_owned())
            })
            .collect()
    }

    /// Answers every held request; returns how many there were.
    pub(crate) fn release(&self) -> usize {
        use futures::FutureExt as _;
        let batch = std::mem::take(&mut *self.pending.lock());
        let count = batch.len();
        for (request, answer) in batch {
            let response = lycoris_github::Transport::send(&*self.replay, request)
                .now_or_never()
                .unwrap_or_else(|| {
                    Err(lycoris_github::TransportError::Other(
                        "the replay answers at once".into(),
                    ))
                });
            let _ = answer.send(response);
        }
        count
    }

    /// Drives `future` to the end, releasing one round trip at a time; returns its output and
    /// the requests in flight in each round trip. `after_each(n)` runs once the call has seen
    /// the answers of round trip `n` and is waiting on the next (to look at what a progressive
    /// call handed over so far).
    pub(crate) fn waves<F: Future>(
        &self,
        future: F,
        mut after_each: impl FnMut(usize),
    ) -> (F::Output, Vec<Vec<String>>) {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
        let mut waves = Vec::new();
        loop {
            if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return (output, waves);
            }
            if !waves.is_empty() {
                after_each(waves.len());
            }
            let wave = self.in_flight();
            assert!(!wave.is_empty(), "the call waits on nothing it sent");
            waves.push(wave);
            self.release();
        }
    }
}

impl lycoris_github::Transport for Held {
    fn send(
        &self,
        request: lycoris_github::Request,
    ) -> futures::future::BoxFuture<
        'static,
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    > {
        use futures::FutureExt as _;
        let (answer, answered) = futures::channel::oneshot::channel();
        self.pending.lock().push((request, answer));
        async move {
            answered.await.unwrap_or_else(|_| {
                Err(lycoris_github::TransportError::Other(
                    "the held request was dropped".into(),
                ))
            })
        }
        .boxed()
    }
}
