//! The single-instance guard: a second launch's message raises the primary's main window,
//! the primary's listener sleeps while idle, and the real executable, launched a second
//! time, hands over and exits 0 within the speed budget without starting GPUI.
//!
//! The executable runs with a cleared environment: no `DISPLAY` and no `WAYLAND_DISPLAY`, so
//! even a broken guard could not open a window anywhere.

use std::path::Path;
use std::time::{Duration, Instant};

use futures::channel::mpsc;
use gpui::TestAppContext;
use lycoris_app::single_instance::{self, Claim, Handoff, Handoffs, Primary, Raise};
use lycoris_store::Paths;

use crate::support::TestApp;

/// Takes the primary role for `paths`, returning its lock and the hand-overs its listener
/// (already running) queues.
fn become_primary(paths: &Paths) -> (lycoris_store::PrimaryLock, Handoffs) {
    match single_instance::claim(paths, &Raise::default()) {
        Claim::Primary(Primary {
            lock,
            handoffs: Some(handoffs),
        }) => (lock, handoffs),
        other => panic!("expected to be the primary: {other:?}"),
    }
}

/// Sleeps on the real clock (the listener is a real thread).
fn real_sleep(duration: Duration) {
    #[expect(
        clippy::disallowed_methods,
        reason = "waits for a real OS thread, which the test executor does not drive"
    )]
    std::thread::sleep(duration);
}

/// The next hand-over the listener queues within two seconds (polled on the real clock: the
/// listener is a foreign thread the test executor must not be woken from).
fn next_handoff(handoffs: &mut Handoffs) -> Option<Handoff> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        if let Ok(handoff) = handoffs.try_recv() {
            return Some(handoff);
        }
        real_sleep(Duration::from_millis(2));
    }
    None
}

/// The whole path of a second launch through the primary's app: the listener queues it,
/// `serve` raises the main window on the UI thread and only then acknowledges it, and the
/// second launch exits as handed over.
#[gpui::test]
fn a_second_launch_raises_the_main_window(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let (_lock, mut handoffs) = become_primary(&paths);
    // `serve` drains a channel on the UI thread. The test scheduler refuses wake-ups from a
    // foreign thread, so the test moves each hand-over from the listener's channel into one
    // it feeds from the test thread; `serve` itself is the code under test.
    let (forward, served) = mpsc::unbounded();
    cx.update(|_, cx| single_instance::serve(served, cx));
    let main = cx.update(|window, _| window.window_handle());
    cx.deactivate_window();
    assert_ne!(cx.update(|_, cx| cx.active_window()), Some(main));

    let raise = Raise::new(&["--flag".into()], Some("token".into()));
    let second = {
        let raise = raise.clone();
        std::thread::spawn(move || single_instance::claim(&paths, &raise))
    };
    let handoff = next_handoff(&mut handoffs).expect("the listener queued the message");
    assert_eq!(handoff.raise(), &raise, "the message reached the listener");
    real_sleep(Duration::from_millis(50));
    assert!(
        !second.is_finished(),
        "the second launch waits until the app has taken the message"
    );
    forward.unbounded_send(handoff).unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.active_window()),
        Some(main),
        "the main window was activated"
    );
    let second = second.join().unwrap();
    assert!(matches!(second, Claim::HandedOff), "{second:?}");
}

/// The voluntary context switches of this process's thread named `name`.
fn context_switches(name: &str) -> Option<u64> {
    for task in std::fs::read_dir("/proc/self/task").ok()? {
        let dir = task.ok()?.path();
        let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        if comm.trim_end() != name {
            continue;
        }
        let status = std::fs::read_to_string(dir.join("status")).ok()?;
        return status
            .lines()
            .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
            .and_then(|count| count.trim().parse().ok());
    }
    None
}

#[gpui::test]
fn the_listener_sleeps_until_a_second_launch_knocks(cx: &mut TestAppContext) {
    let (_app, _cx) = TestApp::new(cx);
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let (_lock, mut handoffs) = become_primary(&paths);
    real_sleep(Duration::from_millis(50));
    let before = context_switches("lycoris-raise").expect("the listener thread runs");
    real_sleep(Duration::from_millis(300));
    assert_eq!(
        context_switches("lycoris-raise"),
        Some(before),
        "blocked in accept: not one wake-up while idle"
    );
    let second = { std::thread::spawn(move || single_instance::claim(&paths, &Raise::default())) };
    next_handoff(&mut handoffs).expect("queued").take();
    assert!(matches!(second.join().unwrap(), Claim::HandedOff));
    assert!(
        context_switches("lycoris-raise").unwrap() > before,
        "and awake for a knock"
    );
}

/// Paths as the executable resolves them from the `XDG_*` variables pointing into `root`.
fn xdg_paths(root: &Path) -> Paths {
    Paths {
        config: root.join("config/lycoris"),
        data: root.join("data/lycoris"),
        state: root.join("state/lycoris"),
        cache: root.join("cache/lycoris"),
        runtime: Some(root.join("runtime/lycoris")),
    }
}

#[test]
fn the_executable_launched_again_hands_over_and_exits_at_once() {
    let root = tempfile::tempdir().unwrap();
    for dir in ["home", "config", "data", "state", "cache", "runtime"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    let paths = xdg_paths(root.path());
    let (_lock, mut handoffs) = become_primary(&paths);
    // The primary's app, on its own thread: takes each hand-over as it is queued.
    let primary = std::thread::spawn(move || {
        let mut raises = Vec::new();
        while raises.len() < 3 {
            let Some(handoff) =
                futures::executor::block_on(futures::StreamExt::next(&mut handoffs))
            else {
                break;
            };
            raises.push(handoff.take());
        }
        raises
    });

    // Spawn to exit of the child alone, best of three: the guard measures the launch, not
    // a machine busy with other builds.
    let mut fastest = Duration::MAX;
    for _ in 0..3 {
        let started = Instant::now();
        #[expect(
            clippy::disallowed_methods,
            reason = "runs the real executable as a second launch"
        )]
        let mut launch = std::process::Command::new(env!("CARGO_BIN_EXE_lycoris"))
            .env_clear()
            .env("HOME", root.path().join("home"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_STATE_HOME", root.path().join("state"))
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .env("XDG_RUNTIME_DIR", root.path().join("runtime"))
            .env("XDG_ACTIVATION_TOKEN", "from-the-desktop")
            .arg("--some-argument")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let output = loop {
            if launch.try_wait().unwrap().is_some() {
                break launch.wait_with_output().unwrap();
            }
            if started.elapsed() > Duration::from_secs(10) {
                launch.kill().ok();
                panic!("the second launch did not exit");
            }
            real_sleep(Duration::from_millis(1));
        };
        fastest = fastest.min(started.elapsed());
        assert!(output.status.success(), "{}", output.status);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "Opened in the running Lycoris.\n"
        );
    }
    let cwd = std::env::current_dir().ok();
    let expected = Raise {
        activation_token: Some("from-the-desktop".into()),
        args: vec!["--some-argument".into()],
        cwd,
    };
    assert_eq!(primary.join().unwrap(), vec![expected; 3]);
    assert!(
        !paths.state.join("logs").exists(),
        "it stopped before logging started, let alone GPUI"
    );
    assert!(
        fastest <= Duration::from_millis(50),
        "the second launch took {fastest:?}"
    );
}
