//! The byte format of an [`OpRecord`], stored in the data database.
//!
//! Layout: the magic `LYOP`, a version byte ([`VERSION`]), then the fields in declaration
//! order. Integers are little-endian; byte strings and lists are prefixed with a `u32` length;
//! an optional value is a `0`/`1` byte followed by the value; an enum is a tag byte followed by
//! its fields; an object id is its 20 raw bytes; an [`OpKind`] is its stable name. Nothing
//! follows the last field.
//!
//! A record written by a newer build (a higher version) is refused with
//! [`OplogDecodeError::NewerVersion`] rather than misread; a future version that changes the
//! layout bumps [`VERSION`] and keeps decoding every older one.
//!
//! # Chains
//!
//! One stored entry can hold several records: a jump across the undo history ("Restore to
//! before this") is the reversal of every step it took, kept together so one undo takes the
//! whole jump back. A chain is the magic `LYOC`, a `u32` count, then each record as a
//! length-prefixed byte string in the layout above ([`OpRecord::encode_chain`],
//! [`OpRecord::decode_chain`]). A build that predates chains refuses one
//! ([`OplogDecodeError::NotARecord`]) rather than misreading it.
//!
//! Versions:
//! - **1**: every field up to the snapshots.
//! - **2**: version 1 followed by [`OpRecord::made_in`] (an optional operation identity). A
//!   record whose `made_in` is `None` is still written as version 1, byte for byte as before,
//!   so only resolutions use version 2 and a build that predates it keeps reading every other
//!   record. Version 1 decodes with `made_in: None`.
//! - **3**: version 2 with [`WorktreeState::LeftOut`] among the states of a path. Written only
//!   for a record that has one, so a build that predates it keeps reading every other record.
//!
//! The working-tree tag of [`WorktreeState::Unrecorded`] is written only in the record of a
//! stage action and in the undo of one. Both name the kind `stage`, which a build that
//! predates it refuses before it reaches the tag, so the tag needed no new version.

use bstr::BString;

use super::{
    IndexEntry, OpKind, OpRecord, PathSnapshot, PathState, RefMove, Snapshot, StashEntry,
    WorktreeState,
};
use crate::{Head, Oid, OperationId};

/// The first bytes of every encoded record.
const MAGIC: &[u8; 4] = b"LYOP";

/// The first bytes of an encoded chain of records (module docs).
const CHAIN_MAGIC: &[u8; 4] = b"LYOC";

/// The newest layout version this build writes and reads (module docs).
const VERSION: u8 = 3;

/// The layout of a record without [`WorktreeState::LeftOut`].
const VERSION_WITHOUT_LEFT_OUT: u8 = 2;

/// The layout without [`OpRecord::made_in`] too, still written for every record with neither.
const VERSION_WITHOUT_OPERATION: u8 = 1;

/// Why bytes could not be decoded as an [`OpRecord`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OplogDecodeError {
    /// The bytes do not start with the record magic.
    #[error("not an oplog record")]
    NotARecord,
    /// The record was written by a newer build with a layout this build does not know.
    #[error("oplog record version {version} is newer than this build supports")]
    NewerVersion {
        /// The version found.
        version: u8,
    },
    /// The bytes end in the middle of a field.
    #[error("oplog record is truncated")]
    Truncated,
    /// A field holds a value no build writes.
    #[error("oplog record has an invalid {what}")]
    Invalid {
        /// The field.
        what: &'static str,
    },
}

impl OpRecord {
    /// The record as bytes, in the oldest layout version that has a place for everything in it
    /// (module docs).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer(Vec::with_capacity(256));
        out.0.extend_from_slice(MAGIC);
        let left_out = self.snapshots.iter().any(|snapshot| match snapshot {
            Snapshot::Path(path) => std::iter::once(&path.before)
                .chain(&path.after)
                .any(|state| state.worktree == WorktreeState::LeftOut),
            Snapshot::Stashes { .. } | Snapshot::BranchConfig { .. } => false,
        });
        out.u8(if left_out {
            VERSION
        } else if self.made_in.is_some() {
            VERSION_WITHOUT_LEFT_OUT
        } else {
            VERSION_WITHOUT_OPERATION
        });
        out.bytes(self.kind.name().as_bytes());
        out.option(self.undoes.as_ref(), |out, kind| {
            out.bytes(kind.name().as_bytes());
        });
        out.i64(self.started_at);
        out.head(&self.head_before);
        out.option(self.head_after.as_ref(), Writer::head);
        out.list(&self.refs, |out, moved| {
            out.bytes(&moved.name);
            out.option(moved.before.as_ref(), |out, oid| out.oid(*oid));
            out.option(moved.after.as_ref(), |out, oid| out.oid(*oid));
        });
        out.list(&self.snapshots, Writer::snapshot);
        if left_out || self.made_in.is_some() {
            out.option(self.made_in.as_ref(), Writer::operation);
        }
        out.0
    }

    /// Reads a record written by [`encode`](OpRecord::encode) of this or an older build.
    pub fn decode(bytes: &[u8]) -> Result<OpRecord, OplogDecodeError> {
        let mut input = Reader(bytes);
        if input.take(MAGIC.len())? != MAGIC {
            return Err(OplogDecodeError::NotARecord);
        }
        let version = match input.u8()? {
            version @ VERSION_WITHOUT_OPERATION..=VERSION => version,
            version if version > VERSION => {
                return Err(OplogDecodeError::NewerVersion { version });
            }
            _ => return Err(OplogDecodeError::Invalid { what: "version" }),
        };
        let mut record = OpRecord {
            kind: input.kind()?,
            undoes: input.option(Reader::kind)?,
            started_at: input.i64()?,
            head_before: input.head()?,
            head_after: input.option(Reader::head)?,
            refs: input.list(|input| {
                Ok(RefMove {
                    name: input.bstring()?,
                    before: input.option(Reader::oid)?,
                    after: input.option(Reader::oid)?,
                })
            })?,
            snapshots: input.list(Reader::snapshot)?,
            made_in: None,
        };
        if version > VERSION_WITHOUT_OPERATION {
            record.made_in = input.option(Reader::operation)?;
        }
        if !input.0.is_empty() {
            return Err(OplogDecodeError::Invalid {
                what: "trailing data",
            });
        }
        Ok(record)
    }

    /// Several records as the bytes of one stored entry, in the order given (module docs,
    /// "Chains").
    pub fn encode_chain(steps: &[OpRecord]) -> Vec<u8> {
        let mut out = Writer(Vec::with_capacity(256 * steps.len() + 8));
        out.0.extend_from_slice(CHAIN_MAGIC);
        out.list(steps, |out, step| out.bytes(&step.encode()));
        out.0
    }

    /// Reads what one stored entry holds: the records of a chain written by
    /// [`encode_chain`](OpRecord::encode_chain), in order, or the single record written by
    /// [`encode`](OpRecord::encode) as a chain of one.
    pub fn decode_chain(bytes: &[u8]) -> Result<Vec<OpRecord>, OplogDecodeError> {
        if !bytes.starts_with(CHAIN_MAGIC) {
            return OpRecord::decode(bytes).map(|record| vec![record]);
        }
        let mut input = Reader(bytes);
        input.take(CHAIN_MAGIC.len())?;
        let steps = input.list(|input| {
            let len = input.len()?;
            OpRecord::decode(input.take(len)?)
        })?;
        if !input.0.is_empty() {
            return Err(OplogDecodeError::Invalid {
                what: "trailing data",
            });
        }
        if steps.is_empty() {
            return Err(OplogDecodeError::Invalid { what: "chain" });
        }
        Ok(steps)
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// A length prefix. Records hold paths, messages and lists far below 4 GiB; a longer one
    /// cannot be produced by git, so saturating is only a guard.
    fn len(&mut self, len: usize) {
        self.u32(u32::try_from(len).unwrap_or(u32::MAX));
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.len(bytes.len());
        self.0.extend_from_slice(bytes);
    }

    fn oid(&mut self, oid: Oid) {
        self.0.extend_from_slice(oid.as_bytes());
    }

    fn option<T>(&mut self, value: Option<&T>, write: impl FnOnce(&mut Writer, &T)) {
        match value {
            None => self.u8(0),
            Some(value) => {
                self.u8(1);
                write(self, value);
            }
        }
    }

    fn list<T>(&mut self, items: &[T], mut write: impl FnMut(&mut Writer, &T)) {
        self.len(items.len());
        for item in items {
            write(self, item);
        }
    }

    fn head(&mut self, head: &Head) {
        match head {
            Head::Branch { name, oid } => {
                self.u8(0);
                self.bytes(name);
                self.oid(*oid);
            }
            Head::Detached { oid } => {
                self.u8(1);
                self.oid(*oid);
            }
            Head::Unborn { name } => {
                self.u8(2);
                self.bytes(name);
            }
        }
    }

    fn snapshot(&mut self, snapshot: &Snapshot) {
        match snapshot {
            Snapshot::Path(path) => {
                self.u8(0);
                self.bytes(&path.path);
                self.path_state(&path.before);
                self.option(path.after.as_ref(), Writer::path_state);
            }
            Snapshot::Stashes { before, after } => {
                self.u8(1);
                self.list(before, Writer::stash_entry);
                self.option(after.as_ref(), |out, after| {
                    out.list(after, Writer::stash_entry);
                });
            }
            Snapshot::BranchConfig { branch, entries } => {
                self.u8(2);
                self.bytes(branch);
                self.list(entries, |out, (key, value)| {
                    out.bytes(key);
                    out.bytes(value);
                });
            }
        }
    }

    fn path_state(&mut self, state: &PathState) {
        self.list(&state.index, |out, entry| {
            out.u32(entry.mode);
            out.oid(entry.oid);
            out.u8(entry.stage);
        });
        match state.worktree {
            WorktreeState::Missing => self.u8(0),
            WorktreeState::MatchesIndex => self.u8(1),
            WorktreeState::File { mode, oid } => {
                self.u8(2);
                self.u32(mode);
                self.oid(oid);
            }
            WorktreeState::Directory => self.u8(3),
            WorktreeState::Unrecorded => self.u8(4),
            WorktreeState::LeftOut => self.u8(5),
        }
    }

    fn stash_entry(&mut self, entry: &StashEntry) {
        self.oid(entry.oid);
        self.bytes(&entry.message);
    }

    fn operation(&mut self, operation: &OperationId) {
        match operation {
            OperationId::None => self.u8(0),
            OperationId::Merge { heads } => {
                self.u8(1);
                self.list(heads, |out, oid| out.oid(*oid));
            }
            OperationId::Rebase { onto, step } => {
                self.u8(2);
                self.option(onto.as_ref(), |out, oid| out.oid(*oid));
                self.len(*step);
            }
            OperationId::CherryPick { oid } => {
                self.u8(3);
                self.option(oid.as_ref(), |out, oid| out.oid(*oid));
            }
            OperationId::Revert { oid } => {
                self.u8(4);
                self.option(oid.as_ref(), |out, oid| out.oid(*oid));
            }
            OperationId::Bisect => self.u8(5),
            OperationId::ApplyMailbox => self.u8(6),
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], OplogDecodeError> {
        let (head, rest) = self
            .0
            .split_at_checked(len)
            .ok_or(OplogDecodeError::Truncated)?;
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], OplogDecodeError> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn u8(&mut self) -> Result<u8, OplogDecodeError> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32, OplogDecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, OplogDecodeError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn len(&mut self) -> Result<usize, OplogDecodeError> {
        usize::try_from(self.u32()?).map_err(|_| OplogDecodeError::Truncated)
    }

    fn bstring(&mut self) -> Result<BString, OplogDecodeError> {
        let len = self.len()?;
        Ok(BString::from(self.take(len)?))
    }

    fn oid(&mut self) -> Result<Oid, OplogDecodeError> {
        let bytes: [u8; 20] = self.array()?;
        Ok(Oid::from(gix::ObjectId::Sha1(bytes)))
    }

    fn kind(&mut self) -> Result<OpKind, OplogDecodeError> {
        let name = self.bstring()?;
        std::str::from_utf8(&name)
            .ok()
            .and_then(OpKind::from_name)
            .ok_or(OplogDecodeError::Invalid { what: "kind" })
    }

    fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Reader<'a>) -> Result<T, OplogDecodeError>,
    ) -> Result<Option<T>, OplogDecodeError> {
        match self.u8()? {
            0 => Ok(None),
            1 => read(self).map(Some),
            _ => Err(OplogDecodeError::Invalid { what: "option tag" }),
        }
    }

    fn list<T>(
        &mut self,
        mut read: impl FnMut(&mut Reader<'a>) -> Result<T, OplogDecodeError>,
    ) -> Result<Vec<T>, OplogDecodeError> {
        let len = self.len()?;
        // Every item takes at least one byte, so a count beyond the remaining bytes is a
        // corrupt record, not a reason to allocate.
        if len > self.0.len() {
            return Err(OplogDecodeError::Truncated);
        }
        (0..len).map(|_| read(self)).collect()
    }

    fn head(&mut self) -> Result<Head, OplogDecodeError> {
        match self.u8()? {
            0 => Ok(Head::Branch {
                name: self.bstring()?,
                oid: self.oid()?,
            }),
            1 => Ok(Head::Detached { oid: self.oid()? }),
            2 => Ok(Head::Unborn {
                name: self.bstring()?,
            }),
            _ => Err(OplogDecodeError::Invalid { what: "head" }),
        }
    }

    fn snapshot(&mut self) -> Result<Snapshot, OplogDecodeError> {
        match self.u8()? {
            0 => Ok(Snapshot::Path(PathSnapshot {
                path: self.bstring()?,
                before: self.path_state()?,
                after: self.option(Reader::path_state)?,
            })),
            1 => Ok(Snapshot::Stashes {
                before: self.list(Reader::stash_entry)?,
                after: self.option(|input| input.list(Reader::stash_entry))?,
            }),
            2 => Ok(Snapshot::BranchConfig {
                branch: self.bstring()?,
                entries: self.list(|input| Ok((input.bstring()?, input.bstring()?)))?,
            }),
            _ => Err(OplogDecodeError::Invalid { what: "snapshot" }),
        }
    }

    fn path_state(&mut self) -> Result<PathState, OplogDecodeError> {
        let index = self.list(|input| {
            Ok(IndexEntry {
                mode: input.u32()?,
                oid: input.oid()?,
                stage: input.u8()?,
            })
        })?;
        let worktree = match self.u8()? {
            0 => WorktreeState::Missing,
            1 => WorktreeState::MatchesIndex,
            2 => WorktreeState::File {
                mode: self.u32()?,
                oid: self.oid()?,
            },
            3 => WorktreeState::Directory,
            4 => WorktreeState::Unrecorded,
            5 => WorktreeState::LeftOut,
            _ => return Err(OplogDecodeError::Invalid { what: "worktree" }),
        };
        Ok(PathState { index, worktree })
    }

    fn stash_entry(&mut self) -> Result<StashEntry, OplogDecodeError> {
        Ok(StashEntry {
            oid: self.oid()?,
            message: self.bstring()?,
        })
    }

    fn operation(&mut self) -> Result<OperationId, OplogDecodeError> {
        Ok(match self.u8()? {
            0 => OperationId::None,
            1 => OperationId::Merge {
                heads: self.list(Reader::oid)?,
            },
            2 => OperationId::Rebase {
                onto: self.option(Reader::oid)?,
                step: self.len()?,
            },
            3 => OperationId::CherryPick {
                oid: self.option(Reader::oid)?,
            },
            4 => OperationId::Revert {
                oid: self.option(Reader::oid)?,
            },
            5 => OperationId::Bisect,
            6 => OperationId::ApplyMailbox,
            _ => return Err(OplogDecodeError::Invalid { what: "operation" }),
        })
    }
}
