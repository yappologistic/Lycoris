//! Submodules: the list with each one's recorded and checked-out commit, and the three
//! actions a user takes on them: initialize, update and sync URLs.
//!
//! git does the work (`git submodule init|update|sync -- <path>`), so `.gitmodules`,
//! `submodule.<name>.update`, credentials and hooks behave as on the command line. The list
//! is `git submodule status` (git's own verdict per submodule) joined with the index (the
//! recorded commit) and `.gitmodules` (name and URL).
//!
//! # Oplog
//!
//! Not recorded (no `OpKind`, no `CaptureScope`): init and sync write configuration only,
//! and update checks out the recorded commit inside the submodule, where git refuses to
//! overwrite local changes.
//!
//! # Threading
//!
//! Everything blocks on subprocesses. [`Repository::update_submodules`] may clone over the
//! network: run it as a network job with an [`Interrupt`].

use bstr::{BStr, BString, ByteSlice as _};

use crate::{GitCommand, GitEnv, GitError, Interrupt, Oid, Progress, Repository};

/// Transports refused for URLs the user did not type into Lycoris themselves, or did not
/// check: a submodule's URL comes from the repository's `.gitmodules`, a URL to clone may be
/// pasted from anywhere. `ext::` runs any command and `fd::` talks over file descriptors.
/// git refuses both by default, but a user's `protocol.allow = always` would let a hostile
/// `.gitmodules` run a command on "Update". Passed through `GIT_CONFIG_COUNT`, which wins
/// over every configuration file and reaches the clones git starts for submodules.
pub(crate) const REFUSED_TRANSPORTS: [(&str, &str); 2] = [
    ("protocol.ext.allow", "never"),
    ("protocol.fd.allow", "never"),
];

/// How a submodule's working tree stands against the commit the superproject records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubmoduleState {
    /// Not initialized: nothing is checked out (`-` in `git submodule status`).
    NotInitialized,
    /// The recorded commit is checked out.
    UpToDate,
    /// Another commit is checked out than the one recorded (`+`).
    OutOfDate,
    /// The superproject has a merge conflict on it (`U`).
    Conflicted,
}

/// One submodule of the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submodule {
    /// Its path in the working tree.
    pub path: BString,
    /// Its name in `.gitmodules` (usually the path); empty when `.gitmodules` has no entry
    /// for the path.
    pub name: BString,
    /// The URL in `.gitmodules`; empty when it has none.
    pub url: BString,
    /// The commit the superproject's index records; `None` while it is conflicted.
    pub recorded: Option<Oid>,
    /// The commit checked out in the submodule; `None` when it is not initialized.
    pub checked_out: Option<Oid>,
    /// How the two compare.
    pub state: SubmoduleState,
}

impl Repository {
    /// Every submodule the index records, in git's (path) order. An empty list costs one
    /// read of the index and no subprocess. Blocks.
    pub fn submodules(&self) -> Result<Vec<Submodule>, GitError> {
        let recorded = self.recorded_submodules()?;
        if recorded.is_empty() {
            return Ok(Vec::new());
        }
        let status = self
            .git()
            .args(["submodule", "status"])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let declared = self.declared_submodules()?;
        let mut submodules: Vec<Submodule> = recorded
            .into_iter()
            .map(|(path, recorded)| {
                let (name, url) = declared
                    .iter()
                    .find(|entry| entry.path == path)
                    .map_or_else(Default::default, |entry| {
                        (entry.name.clone(), entry.url.clone())
                    });
                Submodule {
                    path,
                    name,
                    url,
                    recorded,
                    checked_out: None,
                    state: SubmoduleState::NotInitialized,
                }
            })
            .collect();
        for line in status.stdout.lines() {
            apply_status_line(&mut submodules, line);
        }
        Ok(submodules)
    }

    /// Registers the submodule at `path` in the repository's configuration with the URL
    /// from `.gitmodules` (`git submodule init -- <path>`). Nothing is fetched or checked
    /// out; an already initialized submodule is left as it is. Blocks.
    pub fn init_submodule(&self, path: &BStr) -> Result<(), GitError> {
        self.literal_git()
            .args(["submodule", "init", "--"])
            .arg(path.to_os_str_lossy())
            .run(&Interrupt::new())?
            .ensure_success()
            .map(drop)
    }

    /// Checks out the recorded commit in each of `paths`, cloning and initializing a
    /// submodule that is not there yet (`git submodule update --init -- <paths>`). git
    /// refuses to overwrite local changes inside a submodule; that is the error returned.
    ///
    /// May use the network: `net` is the environment git runs with (a network job's, so git
    /// can ask for credentials; the repository's own otherwise) and `interrupt` cancels it.
    /// `on_progress` sees git's clone and fetch progress. Blocks.
    pub fn update_submodules(
        &self,
        paths: &[&BStr],
        net: &GitEnv,
        interrupt: &Interrupt,
        on_progress: impl FnMut(Progress),
    ) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        REFUSED_TRANSPORTS
            .into_iter()
            .fold(GitCommand::new(self.work_dir()), |command, (key, value)| {
                command.config(key, value)
            })
            .env(&net.clone().with_var("GIT_LITERAL_PATHSPECS", "1"))
            .args(["submodule", "update", "--init", "--progress", "--"])
            .args(paths.iter().map(|path| path.to_os_str_lossy()))
            .on_progress(on_progress)
            .run(interrupt)?
            .ensure_success()
            .map(drop)
    }

    /// Copies the URL of the submodule at `path` from `.gitmodules` into the repository's
    /// configuration and the submodule's own `origin` (`git submodule sync -- <path>`), for
    /// after the URL changed upstream. Blocks.
    pub fn sync_submodule(&self, path: &BStr) -> Result<(), GitError> {
        self.literal_git()
            .args(["submodule", "sync", "--"])
            .arg(path.to_os_str_lossy())
            .run(&Interrupt::new())?
            .ensure_success()
            .map(drop)
    }

    /// The gitlink entries of the index: each submodule path with its recorded commit
    /// (`None` for a conflicted path, which has stages instead of one entry).
    fn recorded_submodules(&self) -> Result<Vec<(BString, Option<Oid>)>, GitError> {
        let repo = self.gix();
        let index = repo
            .index_or_empty()
            .map_err(|error| GitError::gix("cannot read the index", error))?;
        let mut recorded: Vec<(BString, Option<Oid>)> = Vec::new();
        for entry in index.entries() {
            if entry.mode != gix::index::entry::Mode::COMMIT {
                continue;
            }
            let path = entry.path(&index);
            let conflicted = entry.stage_raw() != 0;
            match recorded.last_mut() {
                // The stages of one conflicted path follow each other.
                Some((last, oid)) if last.as_bstr() == path => *oid = None,
                _ => recorded.push((path.to_owned(), (!conflicted).then(|| Oid::from(entry.id)))),
            }
        }
        Ok(recorded)
    }

    /// The `path` and `url` of every `.gitmodules` entry in the working tree; empty when the
    /// file is missing.
    fn declared_submodules(&self) -> Result<Vec<Declared>, GitError> {
        if !self.work_dir().join(".gitmodules").is_file() {
            return Ok(Vec::new());
        }
        let output = self
            .git()
            .args([
                "config",
                "-z",
                "--file",
                ".gitmodules",
                "--get-regexp",
                r"^submodule\..*\.(path|url)$",
            ])
            .background_read()
            .run(&Interrupt::new())?;
        match output.code() {
            Some(0) => Ok(parse_declared(&output.stdout)),
            // Exit code 1: no key matched.
            Some(1) => Ok(Vec::new()),
            _ => Err(output.into_failure()),
        }
    }
}

/// One `.gitmodules` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Declared {
    name: BString,
    path: BString,
    url: BString,
}

/// Parses `git config -z --get-regexp` output for the `path` and `url` keys of
/// `.gitmodules`: records are `submodule.<name>.<key> LF <value> NUL`. The name may itself
/// hold dots.
fn parse_declared(stdout: &[u8]) -> Vec<Declared> {
    let mut declared: Vec<Declared> = Vec::new();
    for record in stdout.split_str("\0") {
        let Some((key, value)) = record.split_once_str("\n") else {
            continue;
        };
        let Some(rest) = key.strip_prefix(b"submodule.") else {
            continue;
        };
        let Some((name, field)) = rest.rsplit_once_str(".") else {
            continue;
        };
        if !declared.iter().any(|entry| entry.name == name) {
            declared.push(Declared {
                name: name.into(),
                ..Declared::default()
            });
        }
        let Some(entry) = declared.iter_mut().find(|entry| entry.name == name) else {
            continue;
        };
        match field {
            b"path" => entry.path = value.into(),
            b"url" => entry.url = value.into(),
            _ => {}
        }
    }
    declared
}

/// Applies one line of `git submodule status` (`<flag><oid> <path>[ (<describe>)]`) to the
/// submodule it names. The path is matched against the known ones, so a path that itself
/// ends in ` (…)` is not mistaken for a description.
fn apply_status_line(submodules: &mut [Submodule], line: &[u8]) {
    let Some((&flag, rest)) = line.split_first() else {
        return;
    };
    let Some((oid, rest)) = rest.split_once_str(" ") else {
        return;
    };
    // The longest known path the line starts with: `deps/a (old)` before `deps/a`.
    let Some(submodule) = submodules
        .iter_mut()
        .filter(|submodule| {
            rest.strip_prefix(submodule.path.as_slice())
                .is_some_and(|after| after.is_empty() || after.starts_with(b" ("))
        })
        .max_by_key(|submodule| submodule.path.len())
    else {
        return;
    };
    let oid = oid.to_str().ok().and_then(|hex| hex.parse::<Oid>().ok());
    match flag {
        b' ' => {
            submodule.state = SubmoduleState::UpToDate;
            submodule.checked_out = oid;
        }
        b'+' => {
            submodule.state = SubmoduleState::OutOfDate;
            submodule.checked_out = oid;
        }
        b'U' => submodule.state = SubmoduleState::Conflicted,
        _ => submodule.state = SubmoduleState::NotInitialized,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submodule(path: &str) -> Submodule {
        Submodule {
            path: path.into(),
            name: path.into(),
            url: BString::default(),
            recorded: None,
            checked_out: None,
            state: SubmoduleState::NotInitialized,
        }
    }

    #[test]
    fn a_status_line_finds_its_path_even_when_it_looks_like_a_description() {
        let hex = "6a2c366a47b235c09e22c366932d35db78fe8243";
        let mut submodules = [submodule("deps/a"), submodule("deps/a (old)")];

        apply_status_line(
            &mut submodules,
            format!("+{hex} deps/a (old) (heads/main)").as_bytes(),
        );
        apply_status_line(&mut submodules, format!(" {hex} deps/a (v1.0)").as_bytes());

        assert_eq!(submodules[0].state, SubmoduleState::UpToDate);
        assert_eq!(submodules[1].state, SubmoduleState::OutOfDate);
        assert_eq!(
            submodules[1].checked_out.map(|oid| oid.to_string()),
            Some(hex.to_owned())
        );
    }

    #[test]
    fn gitmodules_names_may_hold_dots_and_spaces() {
        let text = b"submodule.deps/my lib.v2.path\ndeps/my lib\0\
                     submodule.deps/my lib.v2.url\n../lib.git\0\
                     submodule.other.url\nhttps://example.com/o.git\0";
        let declared = parse_declared(text);
        assert_eq!(
            declared,
            [
                Declared {
                    name: "deps/my lib.v2".into(),
                    path: "deps/my lib".into(),
                    url: "../lib.git".into(),
                },
                Declared {
                    name: "other".into(),
                    path: BString::default(),
                    url: "https://example.com/o.git".into(),
                },
            ]
        );
    }
}
