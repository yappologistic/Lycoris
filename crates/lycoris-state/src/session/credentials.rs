//! Answering git's credential helper and askpass requests.
//!
//! A network job takes a [`GitAccess`] from [`Session::git_access`] (or, for one account,
//! [`Session::git_access_for`]) on the UI thread, then in the background narrows it to the
//! repository's bound account ([`GitAccess::for_repository`]) and calls
//! [`GitAccess::network_env`], which binds a `lycoris_git::credential::Listener` answering
//! with [`GitAccess::answer`] and makes Lycoris git's credential helper for the hosts with an
//! active account. The answer callback runs on a listener thread, never on the UI thread:
//!
//! - **Credential `get`** over HTTPS: the token of one account, with its expiry for expiring
//!   tokens. A narrowed access answers for its host only with its own account (a user name in
//!   the URL that is not that login is refused, and so is a signed-out account: never another
//!   account's token). Otherwise the account is the one the URL names, or the host's default
//!   (the first signed in). Any other host, a non-HTTPS protocol, or a user name that is not
//!   one of the host's accounts is refused (`Cancel`), so a token never goes to another
//!   server or account.
//! - **Credential `erase`** (git says the token was rejected): treated like a 401 from the
//!   API for the account that answered, so it recovers or is signed out.
//! - **Askpass prompts** (an SSH key passphrase, an unknown host key, a user name or password
//!   for another server): queued as a [`CredentialPrompt`] for the UI, while the listener
//!   thread waits for [`Session::answer_prompt`]. A host key is accepted only by an explicit
//!   answer; dropping the prompt cancels it.
//!
//! A question belongs to the operation that asked it: when its [`NetworkEnv`] is dropped (git
//! exited, or the job was cancelled) its questions leave the queue unanswered, which releases
//! the listener thread waiting on them, and [`SessionEvent::PromptsWithdrawn`] tells the UI.
//! A question that operation would still ask afterwards is cancelled at once.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{Context, Task};
use lycoris_git::credential::{
    Answer, CredentialAction, Listener, Prompt, Reply, Request, SecretString,
};
use lycoris_git::{GitEnv, GitError};
use lycoris_github::Secret;
use lycoris_store::{AccountKey, RepoId};
use parking_lot::Mutex;

use super::{Session, SessionEvent};

/// The accounts git may authenticate as, readable from any thread: each host's accounts in
/// sign-in order (the first is the host's default) with the token of the active ones, and the
/// account each bound repository must use.
#[derive(Clone, Default)]
pub(crate) struct GitCredentials {
    table: Arc<Mutex<Table>>,
}

#[derive(Default)]
struct Table {
    by_host: HashMap<String, Vec<GitCredential>>,
    by_repo: HashMap<RepoId, AccountKey>,
}

struct GitCredential {
    login: String,
    /// `None` while the account is signed out: git gets nothing for it.
    token: Option<Secret>,
    expires_at: Option<i64>,
}

impl std::fmt::Debug for GitCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCredentials")
            .field("hosts", &self.helper_hosts(None))
            .finish()
    }
}

impl GitCredentials {
    /// The hosts git should ask Lycoris about, sorted: those with an active account, plus the
    /// host of `only` (a bound account answers for its host even while signed out, so git
    /// gets a refusal from Lycoris rather than another helper's token for someone else).
    pub(crate) fn helper_hosts(&self, only: Option<&AccountKey>) -> Vec<String> {
        let table = self.table.lock();
        let mut hosts: Vec<String> = table
            .by_host
            .iter()
            .filter(|(_, accounts)| accounts.iter().any(|account| account.token.is_some()))
            .map(|(host, _)| host.clone())
            .collect();
        if let Some(only) = only
            && !hosts.contains(&only.host)
        {
            hosts.push(only.host.clone());
        }
        hosts.sort();
        hosts
    }

    /// The account bound to `repo`, if any.
    pub(crate) fn repository_account(&self, repo: RepoId) -> Option<AccountKey> {
        self.table.lock().by_repo.get(&repo).cloned()
    }

    /// The account a credential request is about: `only` for its host; otherwise the account
    /// the URL names, or the host's default. `None` when the request may not be answered
    /// (another protocol, a user name that is not one of the host's accounts, or one that is
    /// not the bound account).
    fn account_for(&self, request: &Request, only: Option<&AccountKey>) -> Option<AccountKey> {
        let Request::Credential {
            protocol,
            host,
            username,
            ..
        } = request
        else {
            return None;
        };
        if protocol != "https" {
            return None;
        }
        let named = username.as_deref().filter(|name| !name.is_empty());
        if let Some(only) = only.filter(|only| &only.host == host) {
            return match named {
                Some(name) if name != only.login => None,
                _ => Some(only.clone()),
            };
        }
        let table = self.table.lock();
        let accounts = table.by_host.get(host)?;
        let account = match named {
            Some(name) => accounts.iter().find(|account| account.login == name)?,
            None => accounts.first()?,
        };
        Some(AccountKey::new(host.clone(), account.login.clone()))
    }

    /// The reply to a credential request, or `None` for an askpass prompt (which needs the
    /// user). Only `get` is answered, and only with the token of the account
    /// [`account_for`](Self::account_for) picks, while it is active.
    pub(crate) fn answer(&self, request: &Request, only: Option<&AccountKey>) -> Option<Reply> {
        let Request::Credential { action, .. } = request else {
            return None;
        };
        if *action != CredentialAction::Get {
            return Some(Reply::Cancel);
        }
        let Some(key) = self.account_for(request, only) else {
            return Some(Reply::Cancel);
        };
        let table = self.table.lock();
        let credential = table
            .by_host
            .get(&key.host)
            .and_then(|accounts| accounts.iter().find(|account| account.login == key.login));
        let Some((token, expires_at)) = credential
            .and_then(|credential| Some((credential.token.as_ref()?, credential.expires_at)))
        else {
            return Some(Reply::Cancel);
        };
        Some(Reply::Credential {
            username: key.login,
            password: SecretString::new(token.expose()),
            expires_at,
        })
    }

    /// Records `key`'s token (`None` while it is signed out), keeping its place among the
    /// host's accounts; a new account goes last.
    pub(super) fn set(&self, key: &AccountKey, token: Option<Secret>, expires_at: Option<i64>) {
        let mut table = self.table.lock();
        let accounts = table.by_host.entry(key.host.clone()).or_default();
        let credential = GitCredential {
            login: key.login.clone(),
            token,
            expires_at,
        };
        match accounts
            .iter_mut()
            .find(|account| account.login == key.login)
        {
            Some(existing) => *existing = credential,
            None => accounts.push(credential),
        }
    }

    /// Forgets `key` (it was removed).
    pub(super) fn remove(&self, key: &AccountKey) {
        let mut table = self.table.lock();
        if let Some(accounts) = table.by_host.get_mut(&key.host) {
            accounts.retain(|account| account.login != key.login);
            if accounts.is_empty() {
                table.by_host.remove(&key.host);
            }
        }
    }

    /// Replaces the repository bindings.
    pub(super) fn set_bindings(&self, by_repo: HashMap<RepoId, AccountKey>) {
        self.table.lock().by_repo = by_repo;
    }
}

/// Identifies a prompt waiting for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PromptId(u64);

/// A question from git or ssh, waiting for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialPrompt {
    /// Its id, for [`Session::answer_prompt`].
    pub id: PromptId,
    /// What git or ssh asks.
    pub prompt: Prompt,
}

/// A message from a listener thread to the session.
enum Wakeup {
    /// A prompt was queued.
    Prompt(PromptId),
    /// git reports that this account's token was rejected.
    Rejected(AccountKey),
    /// These prompts left the queue unanswered: the operation that asked them ended.
    Withdrawn(Vec<PromptId>),
}

/// The prompt queue, shared with listener threads.
struct Queue {
    next_id: u64,
    next_operation: u64,
    /// Operations whose environment is still alive; a question from any other is refused.
    live_operations: Vec<u64>,
    waiting: VecDeque<Waiting>,
}

/// A queued question: what to show, where the answer goes, and the operation that asked it
/// (`None` for a question asked directly through [`GitAccess::ask`]).
struct Waiting {
    prompt: CredentialPrompt,
    reply: oneshot::Sender<Option<SecretString>>,
    operation: Option<u64>,
}

/// The session's side of the prompt queue: the shared queue, the channel listener threads
/// wake the session with, and the task that turns wake-ups into events.
pub(super) struct Prompts {
    queue: Arc<Mutex<Queue>>,
    wakeups: mpsc::UnboundedSender<Wakeup>,
    _receiver: Task<()>,
}

impl Prompts {
    pub(super) fn new(cx: &mut Context<'_, Session>) -> Prompts {
        let (wakeups, mut receiver) = mpsc::unbounded::<Wakeup>();
        let task = cx.spawn(async move |this, cx| {
            while let Some(wakeup) = receiver.next().await {
                let alive = this.update(cx, |session, cx| match wakeup {
                    Wakeup::Prompt(id) => {
                        cx.emit(SessionEvent::PromptAdded(id));
                        cx.notify();
                    }
                    Wakeup::Withdrawn(ids) => {
                        cx.emit(SessionEvent::PromptsWithdrawn(ids));
                        cx.notify();
                    }
                    Wakeup::Rejected(key) => session.recover_or_sign_out(&key, cx),
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Prompts {
            queue: Arc::new(Mutex::new(Queue {
                next_id: 1,
                next_operation: 1,
                live_operations: Vec::new(),
                waiting: VecDeque::new(),
            })),
            wakeups,
            _receiver: task,
        }
    }

    pub(super) fn pending(&self) -> Vec<CredentialPrompt> {
        self.queue
            .lock()
            .waiting
            .iter()
            .map(|waiting| waiting.prompt.clone())
            .collect()
    }

    pub(super) fn answer(&mut self, id: PromptId, answer: Option<SecretString>) -> bool {
        let mut queue = self.queue.lock();
        let Some(index) = queue
            .waiting
            .iter()
            .position(|waiting| waiting.prompt.id == id)
        else {
            return false;
        };
        let Some(waiting) = queue.waiting.remove(index) else {
            return false;
        };
        // The listener thread may have given up (git exited); then nobody needs the answer.
        let _ = waiting.reply.send(answer);
        true
    }
}

impl Drop for Prompts {
    /// The session is going away: nobody will answer, so every waiting prompt is cancelled.
    fn drop(&mut self) {
        self.queue.lock().waiting.clear();
    }
}

/// Everything a background job needs to let git authenticate through Lycoris: the tokens
/// of the active accounts and a way to ask the user. Cheap to clone and `Send`, so take it
/// on the UI thread ([`Session::git_access`]) and use it in the job.
///
/// A narrowed access ([`Session::git_access_for`], [`GitAccess::for_repository`]) answers
/// for its account's host with that account only (module docs).
#[derive(Clone)]
pub struct GitAccess {
    credentials: GitCredentials,
    /// The only account that may answer for its host.
    only: Option<AccountKey>,
    /// Whether git's questions reach the user; [`GitAccess::without_prompts`] turns it off.
    prompts: bool,
    queue: Arc<Mutex<Queue>>,
    wakeups: mpsc::UnboundedSender<Wakeup>,
}

impl std::fmt::Debug for GitAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitAccess")
            .field("credentials", &self.credentials)
            .field("only", &self.only)
            .field("prompts", &self.prompts)
            .finish_non_exhaustive()
    }
}

impl GitAccess {
    /// The account this access is narrowed to, if any.
    pub fn account(&self) -> Option<&AccountKey> {
        self.only.as_ref()
    }

    /// This access for an operation in repository `repo`: narrowed to the account bound to
    /// it when there is one and this access is not narrowed already (an explicit account
    /// wins). Reads the session's bindings as they are now, so call it when the job runs:
    /// a repository rebound since the job was queued uses its new account.
    #[must_use]
    pub fn for_repository(&self, repo: RepoId) -> GitAccess {
        let mut access = self.clone();
        if access.only.is_none() {
            access.only = self.credentials.repository_account(repo);
        }
        access
    }

    /// This access with git's questions (a password, a passphrase, an unknown host key)
    /// answered with a cancel at once instead of shown to the user: for work the user did not
    /// start, like the automatic fetch, which then fails quietly rather than open a sheet
    /// nobody expects. The tokens of signed-in accounts are still given.
    #[must_use]
    pub fn without_prompts(mut self) -> GitAccess {
        self.prompts = false;
        self
    }

    /// The callback a credential `Listener` answers with. It may be called from any thread
    /// and blocks while a prompt waits for the user.
    pub fn answer(&self) -> Answer {
        self.answer_for(None)
    }

    /// [`GitAccess::answer`] for the operation `operation`: its questions are tagged with it.
    fn answer_for(&self, operation: Option<u64>) -> Answer {
        let access = self.clone();
        Arc::new(move |request: Request| {
            if let Request::Credential {
                action: CredentialAction::Erase,
                ..
            } = &request
                && let Some(key) = access
                    .credentials
                    .account_for(&request, access.only.as_ref())
            {
                // The session is gone if this fails; then nothing is signed in anyway.
                let _ = access.wakeups.unbounded_send(Wakeup::Rejected(key));
            }
            if let Some(reply) = access.credentials.answer(&request, access.only.as_ref()) {
                return reply;
            }
            let Request::Askpass(prompt) = request else {
                return Reply::Cancel;
            };
            futures::executor::block_on(access.ask_for(prompt, operation))
        })
    }

    /// Queues `prompt` for the user ([`Session::prompts`], [`SessionEvent::PromptAdded`]) and
    /// resolves with their answer: [`Reply::Text`], or [`Reply::Cancel`] when they dismiss it
    /// or the session goes away, and at once for an access [without
    /// prompts](GitAccess::without_prompts).
    pub fn ask(&self, prompt: Prompt) -> impl Future<Output = Reply> + Send + 'static {
        self.ask_for(prompt, None)
    }

    /// [`GitAccess::ask`] on behalf of `operation`; cancelled at once when it already ended.
    fn ask_for(
        &self,
        prompt: Prompt,
        operation: Option<u64>,
    ) -> impl Future<Output = Reply> + Send + 'static {
        let (reply, answered) = oneshot::channel();
        let id = {
            let mut queue = self.queue.lock();
            let ended =
                operation.is_some_and(|operation| !queue.live_operations.contains(&operation));
            if ended || !self.prompts {
                None
            } else {
                let id = PromptId(queue.next_id);
                queue.next_id += 1;
                queue.waiting.push_back(Waiting {
                    prompt: CredentialPrompt { id, prompt },
                    reply,
                    operation,
                });
                Some(id)
            }
        };
        let queued = id.is_some_and(|id| self.wakeups.unbounded_send(Wakeup::Prompt(id)).is_ok());
        if let (false, Some(id)) = (queued, id) {
            self.queue
                .lock()
                .waiting
                .retain(|waiting| waiting.prompt.id != id);
        }
        async move {
            if !queued {
                return Reply::Cancel;
            }
            match answered.await {
                Ok(Some(text)) => Reply::Text(text),
                Ok(None) | Err(oneshot::Canceled) => Reply::Cancel,
            }
        }
    }

    /// The hosts git should ask Lycoris for credentials: those with an active account, plus
    /// the narrowed account's host.
    pub fn helper_hosts(&self) -> Vec<String> {
        self.credentials.helper_hosts(self.only.as_ref())
    }

    /// Binds a credential listener in `runtime_dir` for one network operation and returns
    /// the environment to run git with: `base` plus the askpass variables and, for every host
    /// with an active account, Lycoris as the only credential helper. Blocking (it creates
    /// the socket): call it from the background job. Keep the result alive until git exits.
    ///
    /// Questions git asks through it belong to this operation: dropping the result withdraws
    /// the ones still waiting (module docs).
    pub fn network_env(&self, runtime_dir: &Path, base: &GitEnv) -> Result<NetworkEnv, GitError> {
        let operation = {
            let mut queue = self.queue.lock();
            let operation = queue.next_operation;
            queue.next_operation += 1;
            queue.live_operations.push(operation);
            operation
        };
        // Built first, so a failed bind below still ends the operation.
        let questions = Questions {
            queue: self.queue.clone(),
            wakeups: self.wakeups.clone(),
            operation,
        };
        let listener = Listener::bind(runtime_dir, self.answer_for(Some(operation)))?;
        let hosts = self.helper_hosts();
        let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
        let env = listener.git_env(base, &hosts);
        Ok(NetworkEnv {
            env,
            listener,
            _questions: questions,
        })
    }
}

impl Session {
    /// The credentials and prompt channel for git network jobs: each host's default account
    /// (or the one a URL names), narrowed per repository by [`GitAccess::for_repository`].
    pub fn git_access(&self) -> GitAccess {
        GitAccess {
            credentials: self.git_credentials.clone(),
            only: None,
            prompts: true,
            queue: self.prompts.queue.clone(),
            wakeups: self.prompts.wakeups.clone(),
        }
    }

    /// [`Session::git_access`] narrowed to `account`: git gets that account's token for its
    /// host and nobody else's, even while it is signed out (then git gets nothing). For work
    /// done as one account outside a bound repository: cloning or publishing as it.
    pub fn git_access_for(&self, account: &AccountKey) -> GitAccess {
        GitAccess {
            only: Some(account.clone()),
            ..self.git_access()
        }
    }
}

/// The environment of one network operation and the listener that answers it. Dropping it
/// closes the listener, deletes its socket and withdraws the operation's waiting questions.
pub struct NetworkEnv {
    /// The environment to run git with.
    pub env: GitEnv,
    listener: Listener,
    _questions: Questions,
}

/// One operation's hold on the prompt queue; dropping it ends the operation.
struct Questions {
    queue: Arc<Mutex<Queue>>,
    wakeups: mpsc::UnboundedSender<Wakeup>,
    operation: u64,
}

impl Drop for Questions {
    /// Ends the operation and withdraws its waiting questions. Dropping their reply senders
    /// resolves each `ask` with `Cancel`, which releases the listener thread blocked on it.
    fn drop(&mut self) {
        let withdrawn: Vec<Waiting> = {
            let mut queue = self.queue.lock();
            queue.live_operations.retain(|live| *live != self.operation);
            let (gone, kept): (VecDeque<Waiting>, VecDeque<Waiting>) =
                std::mem::take(&mut queue.waiting)
                    .into_iter()
                    .partition(|waiting| waiting.operation == Some(self.operation));
            queue.waiting = kept;
            gone.into()
        };
        if withdrawn.is_empty() {
            return;
        }
        let ids = withdrawn.iter().map(|waiting| waiting.prompt.id).collect();
        drop(withdrawn);
        // The session is gone if this fails; then nobody shows the questions anyway.
        let _ = self.wakeups.unbounded_send(Wakeup::Withdrawn(ids));
    }
}

impl std::fmt::Debug for NetworkEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkEnv")
            .field("socket", &self.listener.socket_path())
            .finish_non_exhaustive()
    }
}
