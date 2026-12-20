//! Fetch end to end, measured: how long a fetch job takes from the moment it is
//! queued to the moment the refreshed snapshot is published, next to plain `git fetch` of
//! the same update into a twin clone. Ignored: it needs a prepared fixture and prints
//! timings.
//!
//! `LYCORIS_SYNC_BENCH` names a directory holding `remote.git` (a bare repository, ideally
//! with thousands of branches and tags), `lycoris` and `plain` (two clones of it with the
//! same refs) and `bump.sh <remote> <n>` (moves a few of the remote's branches and adds a
//! tag). Each round bumps the remote, fetches it into `plain` with `git fetch`, then into
//! `lycoris` through the write queue, and reports the median of the rounds.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, TestAppContext};
use lycoris_git::{FetchRequest, GitEnv, RepositoryOptions, command_log};
use lycoris_state::{Job, RefreshScope, RepositoryEvent, RepositoryModel};

use crate::support::{record_events, temp_paths};

const ROUNDS: usize = 5;

#[expect(
    clippy::disallowed_methods,
    reason = "the fixture's own script and the plain-git baseline run outside lycoris-git on purpose"
)]
fn run(dir: &Path, program: &str, args: &[&str]) -> Duration {
    let started = Instant::now();
    let status = std::process::Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "{program} {args:?} failed in {}",
        dir.display()
    );
    started.elapsed()
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn ms(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.0)
}

#[gpui::test]
#[ignore = "measurement: a fetch from LYCORIS_SYNC_BENCH's remote.git, end to end; prints timings"]
#[expect(
    clippy::disallowed_methods,
    reason = "a measurement: the fixture folder and the refresh scope come from the caller"
)]
async fn bench_fetch_end_to_end(cx: &mut TestAppContext) {
    let root = std::env::var_os("LYCORIS_SYNC_BENCH")
        .map(PathBuf::from)
        .expect("set LYCORIS_SYNC_BENCH to the folder holding remote.git, lycoris and plain");
    let remote = root.join("remote.git");
    let (_dir, paths) = temp_paths();
    let services = lycoris_state::Services {
        db: std::sync::Arc::new(lycoris_store::DataDb::open(&paths).unwrap()),
        options: RepositoryOptions {
            env: GitEnv::user(),
            ..RepositoryOptions::default()
        },
        watcher: None,
        tasks: cx.new(|_| lycoris_state::TaskCenter::new()),
        notices: cx.new(|_| lycoris_state::NoticeCenter::new()),
    };
    let path = root.join("lycoris");
    let id = services.db.add_repo(&path, chrono::Utc::now()).unwrap();
    let model = cx.new(|_| RepositoryModel::new(id, path, services.clone()));
    model.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    let events = record_events(&model, cx);
    let scope = std::env::var("LYCORIS_SYNC_BENCH_SCOPE").ok();

    let (mut plain, mut total, mut git, mut refreshed) = (vec![], vec![], vec![], vec![]);
    for round in 0..ROUNDS {
        let bump = format!("bump-{}-{round}", std::process::id());
        run(&root, "bash", &["bump.sh", remote.to_str().unwrap(), &bump]);
        plain.push(run(&root.join("plain"), "git", &["fetch"]));

        let logged = command_log().recorded();
        events.lock().clear();
        let mut job = Job::network("Fetching", |job| {
            job.repository().fetch(
                &FetchRequest::all(),
                job.repository().env(),
                |progress| job.report(progress),
                job.interrupt(),
            )
        });
        if scope.as_deref() == Some("refs") {
            job = job.refreshes(RefreshScope::REFS);
        }
        let started = Instant::now();
        let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
        let outcome = outcome.await.unwrap();
        total.push(started.elapsed());
        assert!(!outcome.value.updates.is_empty(), "the bump was fetched");
        let fetch = command_log()
            .entries()
            .into_iter()
            .filter(|entry| entry.sequence > logged && entry.line.contains(" fetch "))
            .map(|entry| entry.duration)
            .sum::<Duration>();
        git.push(fetch);
        refreshed.extend(events.lock().iter().filter_map(|event| match event {
            RepositoryEvent::SnapshotChanged(scope) => Some(format!("{scope:?}")),
            _ => None,
        }));
    }

    // The refresh alone, with nothing new: what every fetch pays after git.
    let refresh = |scope: RefreshScope, cx: &mut TestAppContext| {
        let mut samples = Vec::new();
        for _ in 0..ROUNDS {
            let started = Instant::now();
            model.update(cx, |model, cx| model.refresh(scope, cx));
            cx.run_until_parked();
            samples.push(started.elapsed());
        }
        median(samples)
    };
    let everything = refresh(RefreshScope::ALL.without(RefreshScope::CONFIG), cx);
    let refs = refresh(
        RefreshScope::HEAD | RefreshScope::BRANCHES | RefreshScope::TAGS,
        cx,
    );
    let overhead: Vec<Duration> = total
        .iter()
        .zip(&git)
        .map(|(total, git)| total.saturating_sub(*git))
        .collect();
    let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    println!(
        "fetch, median of {ROUNDS} (load {}): plain git fetch {}; lycoris job {} \
         (its git fetch {}, the rest {}); refresh after git: everything {}, refs only {}; \
         refreshed scopes {refreshed:?}",
        load.trim(),
        ms(median(plain)),
        ms(median(total)),
        ms(median(git)),
        ms(median(overhead)),
        ms(everything),
        ms(refs),
    );
}
