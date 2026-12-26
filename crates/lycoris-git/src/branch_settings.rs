//! The `branch.<name>.*` settings of local branches: reading them for undo, removing them with
//! their branches and putting them back.
//!
//! git's config command handles one section, or one value, per process, and each process reads
//! and writes the whole file. For a clean-up of hundreds of merged branches that adds up to
//! minutes, so from [`MANY`] branches on the file is edited once, here. Only a file whose
//! branch sections all look as git writes them is edited; its other lines stay as they are, and
//! the result is byte for byte what the commands leave. (Except for a branch with a `]` in its
//! name: git cannot remove the section of one, this does.) Any other file is left to git.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

use bstr::{BStr, BString, ByteSlice as _};

use crate::{GitError, Interrupt, Repository};

/// From how many branches on the config file is edited here.
const MANY: usize = 10;

/// git refuses to edit a file with a line this long.
const LONGEST_LINE: usize = 512 * 1024;

/// The settings of one branch in file order, as `(variable, value)`.
pub(crate) type Settings = Vec<(BString, BString)>;

impl Repository {
    /// The settings of each of `branches` in the repository's own config file, in that order.
    /// One `git config --list`, or none without a branch.
    pub(crate) fn branch_settings(&self, branches: &[BString]) -> Result<Vec<Settings>, GitError> {
        if branches.is_empty() {
            return Ok(Vec::new());
        }
        let output = self
            .git()
            .args(["config", "--local", "--list", "-z"])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let mut found: HashMap<&BStr, Settings> = branches
            .iter()
            .map(|branch| (branch.as_bstr(), Vec::new()))
            .collect();
        for record in output.stdout.split_str("\0") {
            // `key\nvalue`, or just `key` for a value-less boolean.
            let (key, value) = record.split_once_str("\n").unwrap_or((record, b""));
            // A branch name may contain dots; a variable name never does.
            let Some((branch, variable)) = key
                .strip_prefix(b"branch.")
                .and_then(|rest| rest.rsplit_once_str("."))
            else {
                continue;
            };
            if let Some(settings) = found.get_mut(branch.as_bstr())
                && !variable.is_empty()
            {
                settings.push((variable.into(), value.into()));
            }
        }
        Ok(branches
            .iter()
            .map(|branch| found.get(branch.as_bstr()).cloned().unwrap_or_default())
            .collect())
    }

    /// Removes the settings of deleted branches; having none is fine.
    pub(crate) fn remove_branch_settings(&self, names: &[BString]) -> Result<(), GitError> {
        if names.len() >= MANY && self.edit_config(|config| edited(config, names, &[]))? {
            return Ok(());
        }
        for name in names {
            let output = self
                .git()
                .args(["config", "--local", "--remove-section"])
                .arg(OsStr::from_bytes(&section(name)))
                .run(&Interrupt::new())?;
            if !output.success()
                && !output
                    .stderr
                    .to_ascii_lowercase()
                    .contains_str("no such section")
            {
                return Err(output.into_failure());
            }
        }
        Ok(())
    }

    /// Replaces the settings of each branch with the ones beside it, which may be none.
    pub(crate) fn restore_branch_settings(
        &self,
        branches: &[(BString, Settings)],
    ) -> Result<(), GitError> {
        let names: Vec<BString> = branches.iter().map(|(name, _)| name.clone()).collect();
        let present: Vec<BString> = self
            .branch_settings(&names)?
            .into_iter()
            .zip(&names)
            .filter(|(settings, _)| !settings.is_empty())
            .map(|(_, name)| name.clone())
            .collect();
        if branches.len() >= MANY
            && self.edit_config(|config| edited(config, &present, branches))?
        {
            return Ok(());
        }
        for (name, settings) in branches {
            // Read again: another process may have written some since, which is one reason for
            // the edit to decline.
            let present = self.branch_settings(std::slice::from_ref(name))?;
            if present.iter().any(|settings| !settings.is_empty()) {
                self.git()
                    .args(["config", "--local", "--remove-section", "--end-of-options"])
                    .arg(OsStr::from_bytes(&section(name)))
                    .run(&Interrupt::new())?
                    .ensure_success()?;
            }
            for (variable, value) in settings {
                let mut key = section(name);
                key.push(b'.');
                key.extend_from_slice(variable);
                self.git()
                    .args(["config", "--local", "--add", "--end-of-options"])
                    .arg(OsStr::from_bytes(&key))
                    .arg(OsStr::from_bytes(value))
                    .run(&Interrupt::new())?
                    .ensure_success()?;
            }
        }
        Ok(())
    }

    /// Replaces the repository's config file with what `edit` makes of it, holding git's lock
    /// on it. `false`, with nothing changed, when `edit` declines, when there is no such file
    /// or when another process holds the lock (git then says so).
    fn edit_config(&self, edit: impl FnOnce(&[u8]) -> Option<Vec<u8>>) -> Result<bool, GitError> {
        // git follows a link here too, and replaces the file it leads to.
        let Ok(path) = self.layout().common_dir.join("config").canonicalize() else {
            return Ok(false);
        };
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock)
        else {
            return Ok(false);
        };
        let written = (|| {
            let config = std::fs::read(&path)?;
            let Some(edited) = edit(&config) else {
                return Ok(false);
            };
            if edited == config {
                std::fs::remove_file(&lock)?;
                return Ok(true);
            }
            file.write_all(&edited)?;
            let mode = std::fs::metadata(&path)?.permissions().mode() & 0o7777;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            file.sync_all()?;
            std::fs::rename(&lock, &path)?;
            Ok(true)
        })();
        if !matches!(written, Ok(true)) {
            // Still ours: only the rename gives it up.
            let _ = std::fs::remove_file(&lock);
        }
        written.map_err(|source| GitError::WriteFile { path, source })
    }
}

/// `branch.<name>`, the section as `git config` names it.
fn section(name: &BString) -> BString {
    let mut section = BString::from("branch.");
    section.extend_from_slice(name);
    section
}

/// `config` without the sections of the branches `removed` and with one section at its end for
/// each of `restored` that has settings. `None` when git's commands could do something else:
/// a branch section is written in an unusual way, or a restored branch has one already.
fn edited(config: &[u8], removed: &[BString], restored: &[(BString, Settings)]) -> Option<Vec<u8>> {
    let removed: HashSet<&BStr> = removed.iter().map(|name| name.as_bstr()).collect();
    let mut kept: HashSet<BString> = HashSet::new();
    let mut out = Vec::with_capacity(config.len());
    let mut removing = false;
    for line in config.lines_with_terminator() {
        // A value that goes on in the next line can make a header part of itself.
        let goes_on = line.trim_ascii_end().ends_with(b"\\");
        if line.len() >= LONGEST_LINE || line.contains(&0) || goes_on {
            return None;
        }
        if line.to_ascii_lowercase().contains_str("[branch") {
            let name = branch_of(line)?;
            removing = removed.contains(name.as_bstr());
            if !removing {
                kept.insert(name);
            }
        } else if line.trim_ascii_start().starts_with(b"[") {
            removing = false;
        }
        if !removing {
            out.extend_from_slice(line);
        }
    }
    for (name, settings) in restored {
        // Settings go into a section that is there already, wherever that is.
        if !kept.insert(name.clone()) {
            return None;
        }
        if settings.is_empty() {
            continue;
        }
        if out.last().is_some_and(|&last| last != b'\n') {
            out.push(b'\n');
        }
        out.extend_from_slice(b"[branch \"");
        for &byte in name.iter() {
            if matches!(byte, b'"' | b'\\') {
                out.push(b'\\');
            }
            out.push(byte);
        }
        out.extend_from_slice(b"\"]\n");
        for (variable, value) in settings {
            out.push(b'\t');
            out.extend_from_slice(variable);
            out.extend_from_slice(b" = ");
            write_value(value, &mut out)?;
            out.push(b'\n');
        }
    }
    Some(out)
}

/// The branch of the header `line` when it is `[branch "<name>"]` and nothing else.
fn branch_of(line: &[u8]) -> Option<BString> {
    let mut bytes = line.trim_ascii_start().strip_prefix(b"[branch \"")?.iter();
    let mut name = BString::default();
    loop {
        match bytes.next()? {
            b'"' => break,
            b'\\' => name.push(*bytes.next()?),
            byte => name.push(*byte),
        }
    }
    let rest = bytes.as_slice().strip_prefix(b"]")?;
    rest.trim_ascii().is_empty().then_some(name)
}

/// Writes `value` as git does. `None` for a carriage return, which git versions quote
/// differently.
fn write_value(value: &BString, out: &mut Vec<u8>) -> Option<()> {
    let quoted = value.starts_with(b" ")
        || value.ends_with(b" ")
        || value.iter().any(|byte| matches!(byte, b';' | b'#'));
    if quoted {
        out.push(b'"');
    }
    for &byte in value.iter() {
        match byte {
            b'\r' => return None,
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'"' | b'\\' => out.extend_from_slice(&[b'\\', byte]),
            _ => out.push(byte),
        }
    }
    if quoted {
        out.push(b'"');
    }
    Some(())
}
