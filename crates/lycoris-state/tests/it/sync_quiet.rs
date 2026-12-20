//! An automatic fetch never asks: git's questions through an access without
//! prompts are answered with a cancel at once, nothing reaches the user, and the helper git
//! started is released instead of waiting for a sheet nobody expects.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, TestAppContext};
use lycoris_git::GitEnv;
use lycoris_git::credential::{IpcEndpoint, Prompt, Reply, Request};
use lycoris_state::{Session, SessionEvent};
use lycoris_store::MemoryStore;
use parking_lot::Mutex;

use crate::support::{FakeGh, replay, session};

fn quiet_session(cx: &mut TestAppContext) -> Entity<Session> {
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        replay(serde_json::json!([])),
        Arc::new(FakeGh::default()),
    );
    session
}

fn events_of(cx: &mut TestAppContext, session: &Entity<Session>) -> Arc<Mutex<Vec<SessionEvent>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    cx.update(|cx| {
        cx.subscribe(session, move |_, event: &SessionEvent, _| {
            sink.lock().push(event.clone());
        })
        .detach();
    });
    events
}

#[gpui::test]
fn an_access_without_prompts_cancels_every_question_at_once(cx: &mut TestAppContext) {
    let session = quiet_session(cx);
    let events = events_of(cx, &session);
    let access = session.read_with(cx, |session, _| session.git_access().without_prompts());

    let passphrase = Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    };
    assert_eq!(
        (access.answer())(Request::Askpass(passphrase)),
        Reply::Cancel
    );
    let asked = cx.executor().spawn(access.ask(Prompt::Other {
        text: "Password for 'https://git.example': ".to_owned(),
    }));
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(asked), Reply::Cancel);

    assert!(session.read_with(cx, |session, _| session.prompts().is_empty()));
    assert!(
        !events
            .lock()
            .iter()
            .any(|event| matches!(event, SessionEvent::PromptAdded(_))),
        "nothing was shown"
    );
}

#[gpui::test]
fn gits_helper_gets_no_answer_at_once_through_an_access_without_prompts(cx: &mut TestAppContext) {
    // Real listener and helper threads: the scheduler's non-deterministic mode.
    cx.executor().allow_parking();
    let session = quiet_session(cx);
    let access = session.read_with(cx, |session, _| session.git_access().without_prompts());
    let runtime = tempfile::tempdir().unwrap();
    let network = access.network_env(runtime.path(), &GitEnv::user()).unwrap();
    let var = |name: &str| network.env.var(name).unwrap().unwrap().to_owned();
    let endpoint = IpcEndpoint {
        socket: var("LYCORIS_IPC").into(),
        nonce: var("LYCORIS_IPC_NONCE").to_str().unwrap().to_owned(),
    };
    let (sent, helper_done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = lycoris_git::credential::run_askpass(
            "Password for 'https://git.example': ",
            Some(&endpoint),
        );
        let _ = sent.send(answer.map(|answer| answer.is_some()).ok());
    });

    let mut answered = None;
    for _ in 0..500 {
        cx.run_until_parked();
        if let Ok(answer) = helper_done.recv_timeout(Duration::from_millis(10)) {
            answered = Some(answer);
            break;
        }
    }
    assert_eq!(
        answered,
        Some(Some(false)),
        "git hears no answer, so it fails"
    );
    assert!(session.read_with(cx, |session, _| session.prompts().is_empty()));
    drop(network);
}
