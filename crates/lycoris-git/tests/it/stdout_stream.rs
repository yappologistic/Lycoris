//! `GitCommand::on_stdout` against real git: chunks reach the caller while git still runs,
//! nothing is buffered twice, and an interrupt in the middle of a stream kills the group.

use std::io::Write as _;
use std::time::{Duration, Instant};

use lycoris_git::{GitCommand, GitError, Interrupt};
use lycoris_testkit::TestRepo;

use crate::support::env;

#[test]
fn chunks_arrive_while_git_is_still_running() {
    let repo = TestRepo::new();
    let gate = repo.path().join("gate.fifo");
    // The alias makes a pipe, prints, blocks on it until somebody writes to it, then prints again:
    // only a caller that received the first chunk before the exit can let it finish.
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut opened = false;
    let output = GitCommand::new(repo.path())
        .config(
            "alias.gated",
            "!mkfifo gate.fifo; echo first; read line < gate.fifo; echo \"second $line\"",
        )
        .arg("gated")
        .env(&env(&repo))
        .deadline(Duration::from_secs(20))
        .on_stdout(|chunk| {
            chunks.push(chunk.to_vec());
            if !opened {
                opened = true;
                let mut pipe = std::fs::OpenOptions::new().write(true).open(&gate).unwrap();
                pipe.write_all(b"released\n").unwrap();
            }
        })
        .run(&Interrupt::new())
        .unwrap();
    assert!(output.success(), "{output:?}");
    assert!(
        output.stdout.is_empty(),
        "a streamed run keeps no copy of stdout"
    );
    assert_eq!(chunks.first().map(Vec::as_slice), Some(&b"first\n"[..]));
    assert_eq!(chunks.concat(), b"first\nsecond released\n");
}

#[test]
fn a_stream_delivers_ten_megabytes_in_order_without_keeping_them() {
    let repo = TestRepo::new();
    let big: Vec<u8> = (0..10 * 1024 * 1024u32)
        .map(|at| b'a' + (at % 23) as u8)
        .collect();
    let stored = GitCommand::new(repo.path())
        .args(["hash-object", "-w", "--stdin"])
        .stdin(big.clone())
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap();
    let oid = String::from_utf8(stored.stdout).unwrap();
    let gate = repo.path().join("gate.fifo");
    let mut received = Vec::new();
    let mut calls = 0usize;
    let mut largest = 0usize;
    let mut released = false;
    // git prints the 10 MB, then waits on a pipe that only a caller holding every byte opens
    // (a runner that kept the output and replayed it after the exit passed this test).
    // Such a runner never sees a byte while git runs, so git waits until the deadline kills it.
    let output = GitCommand::new(repo.path())
        .config(
            "alias.gated",
            format!(
                "!mkfifo gate.fifo; git cat-file blob {}; read line < gate.fifo",
                oid.trim()
            ),
        )
        .arg("gated")
        .env(&env(&repo))
        .deadline(Duration::from_secs(20))
        .on_stdout(|chunk| {
            calls += 1;
            largest = largest.max(chunk.len());
            received.extend_from_slice(chunk);
            if !released && received.len() == big.len() {
                released = true;
                // Opening the pipe waits for git's side; from a thread, so a runner that
                // replays after the exit fails at the deadline instead of hanging here.
                let gate = gate.clone();
                std::thread::spawn(move || {
                    if let Ok(mut pipe) = std::fs::OpenOptions::new().write(true).open(&gate) {
                        let _ = pipe.write_all(b"done\n");
                    }
                });
            }
        })
        .run(&Interrupt::new())
        .unwrap();
    assert!(released, "every byte arrived while git still ran");
    assert!(output.success());
    assert_eq!(output.stdout, b"");
    assert!(received == big, "every byte, in order");
    assert!(calls > 1, "delivered in pieces, not as one buffer");
    assert!(largest <= 64 * 1024, "{largest}");
}

#[test]
fn an_interrupt_in_the_middle_of_a_stream_kills_the_group() {
    let repo = TestRepo::new();
    let interrupt = Interrupt::new();
    let trigger = interrupt.clone();
    let mut seen = Vec::new();
    let started = Instant::now();
    // `sleep` inherits stdout: the run can only return early if the whole group dies.
    let result = GitCommand::new(repo.path())
        .config("alias.endless", "!echo first; sleep 60 & wait; echo never")
        .arg("endless")
        .env(&env(&repo))
        .on_stdout(|chunk| {
            seen.extend_from_slice(chunk);
            trigger.interrupt();
        })
        .run(&interrupt);
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(seen, b"first\n", "nothing printed after the interrupt");
}

#[test]
fn a_failing_streamed_command_still_reports_stderr_and_status() {
    let repo = TestRepo::new();
    let mut seen = Vec::new();
    let output = GitCommand::new(repo.path())
        .args([
            "cat-file",
            "blob",
            "0000000000000000000000000000000000000001",
        ])
        .env(&env(&repo))
        .on_stdout(|chunk| seen.extend_from_slice(chunk))
        .run(&Interrupt::new())
        .unwrap();
    assert!(!output.success());
    assert_eq!(seen, b"");
    assert_ne!(output.stderr, b"");
}
