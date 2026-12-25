//! Tags: listing, and creating and deleting local tags. Pushing and deleting remote
//! tags belong to the sync module.
//!
//! The list is read with gix (no subprocess); writes run `git tag`, so `tag.gpgSign`,
//! `gpg.format` and the user's signing key apply exactly as on the command line.

use bstr::{BString, ByteSlice as _};

use crate::ref_scan::{RefTargets, present};
use crate::{GitError, Interrupt, Listed, Oid, RefError, Repository, Signature, UnreadableRef};

/// A tag, as `git for-each-ref refs/tags` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    /// The short name (`v1.0`).
    pub name: BString,
    /// The commit the tag points at, after peeling annotated tags (and tags of tags).
    pub target: Oid,
    /// The tag object's message and tagger, for an annotated tag; `None` for a lightweight
    /// tag.
    pub annotation: Option<TagAnnotation>,
}

/// What an annotated tag object records besides its target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagAnnotation {
    /// The message, without any signature block.
    pub message: BString,
    /// Who made the tag and when; very old tags may lack it.
    pub tagger: Option<Signature>,
}

/// A tag to create with [`Repository::create_tag`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTag {
    /// The short name (`v1.0`).
    pub name: String,
    /// The commit to tag.
    pub target: Oid,
    /// `Some` makes an annotated tag with this message (signed when `tag.gpgSign` is set);
    /// `None` makes a lightweight tag, which is never signed.
    pub message: Option<String>,
}

/// What [`Repository::create_tag`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagOutcome {
    /// The tag exists now.
    Created,
    /// `tag.gpgSign` asked for a signature and signing failed; no tag was created. `output`
    /// is git's stderr (the signing program's message), shown verbatim.
    SigningFailed {
        /// git's stderr.
        output: String,
    },
}

impl Repository {
    /// The tags [`Repository::list_tags`] could read, without the ones it left out.
    pub fn tags(&self) -> Result<Vec<Tag>, GitError> {
        Ok(self.list_tags()?.items)
    }

    /// Lists tags sorted by name, as `git for-each-ref refs/tags`, leaving out tags in hidden
    /// namespaces and tags that do not lead to a commit (a tag of a tree or a blob).
    ///
    /// A tag that cannot be read (an empty or garbled ref file, a missing or undecodable
    /// object) is left out and returned in [`Listed::unreadable`], as git ignores a broken
    /// ref; only a failure to list at all is an error. A tag whose target the commit-graph
    /// lists is known to be a commit without reading it.
    pub fn list_tags(&self) -> Result<Listed<Tag>, GitError> {
        self.list_refs(|| self.read_tags())
    }

    fn read_tags(&self) -> Result<Listed<Tag>, GitError> {
        let repo = self.gix();
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let iter = platform
            .tags()
            .map_err(|error| GitError::gix("cannot list tags", error))?;
        let targets = RefTargets::new(self, &repo);
        let mut tags = Vec::new();
        let mut unreadable = Vec::new();
        for reference in iter.filter_map(|listed| present(&repo, listed)) {
            let mut reference = match reference {
                Ok(reference) => reference,
                Err(error) => {
                    let Some(broken) = UnreadableRef::undecodable(&error) else {
                        return Err(GitError::gix("cannot list tags", error));
                    };
                    if !self.hidden_refs().is_hidden(broken.name.as_bstr()) {
                        unreadable.push(broken);
                    }
                    continue;
                }
            };
            let full_name = reference.name().as_bstr().to_owned();
            if self.hidden_refs().is_hidden(full_name.as_bstr()) {
                continue;
            }
            let Some(direct) = reference.target().try_id().map(ToOwned::to_owned) else {
                continue;
            };
            let resolved = match targets.resolve(&mut reference) {
                Ok(resolved) => resolved,
                Err(error) => {
                    unreadable.push(UnreadableRef::unresolved(full_name.as_bstr(), error));
                    continue;
                }
            };
            let target = resolved.id;
            let peeled_kind = if resolved.is_graph_commit() {
                gix::object::Kind::Commit
            } else {
                match repo.find_header(target) {
                    Ok(header) => header.kind(),
                    Err(error) => {
                        unreadable.push(UnreadableRef::unresolved(full_name.as_bstr(), error));
                        continue;
                    }
                }
            };
            if peeled_kind != gix::object::Kind::Commit {
                continue;
            }
            let annotation = if direct == target {
                None
            } else {
                match annotation(&repo, direct) {
                    Ok(annotation) => annotation,
                    Err(error) => {
                        unreadable.push(UnreadableRef::unresolved(full_name.as_bstr(), error));
                        continue;
                    }
                }
            };
            tags.push(Tag {
                name: reference.name().shorten().to_owned(),
                target: target.into(),
                annotation,
            });
        }
        tags.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Listed {
            items: tags,
            unreadable,
        })
    }

    /// Creates a local tag. An annotated tag's message goes through stdin with git's
    /// `whitespace` cleanup, like a commit message. A name that cannot exist beside the tags
    /// there are (`v1/rc` beside `v1`) is refused with a sentence naming the tag in the way
    /// ([`GitError::Refused`]).
    ///
    /// Not destructive; recorded as [`OpKind::TagCreate`](crate::OpKind).
    pub fn create_tag(&self, tag: &NewTag) -> Result<TagOutcome, RefError> {
        let full = format!("refs/tags/{}", tag.name);
        if tag.name.starts_with('-') || !self.is_valid_ref_name(&full)? {
            return Err(RefError::InvalidName {
                name: tag.name.clone(),
            });
        }
        if self.ref_value(full.as_bytes().as_bstr())?.is_some() {
            return Err(RefError::Exists {
                name: tag.name.clone(),
            });
        }
        if let Some(reason) = self.name_clash("refs/tags/", &tag.name, "tag", None)? {
            return Err(RefError::Git(GitError::Refused { reason }));
        }
        let target = tag.target.to_string();
        let command = match &tag.message {
            Some(message) => self
                .git()
                .args(["tag", "--annotate", "--cleanup=whitespace", "-F", "-"])
                .args(["--end-of-options", &tag.name, &target])
                .stdin(message.as_bytes()),
            // `--no-sign`: with `tag.gpgSign` set, git would otherwise insist on a message.
            None => self
                .git()
                .args(["tag", "--no-sign", "--end-of-options", &tag.name, &target]),
        };
        let output = command.run(&Interrupt::new())?;
        if output.success() {
            return Ok(TagOutcome::Created);
        }
        if output
            .stderr
            .as_bstr()
            .contains_str("unable to sign the tag")
        {
            return Ok(TagOutcome::SigningFailed {
                output: String::from_utf8_lossy(&output.stderr)
                    .trim_end()
                    .to_owned(),
            });
        }
        Err(RefError::Git(output.into_failure()))
    }

    /// Deletes the local tag `name` and returns the object it pointed at (the tag object of
    /// an annotated tag), which the undo needs to recreate it.
    ///
    /// Destructive: the write queue records [`OpKind::TagDelete`](crate::OpKind) first.
    pub fn delete_tag(&self, name: &str) -> Result<Oid, RefError> {
        let full = format!("refs/tags/{name}");
        let Some(oid) = self.ref_value(full.as_bytes().as_bstr())? else {
            return Err(RefError::NotFound {
                name: name.to_owned(),
            });
        };
        self.git()
            .args([
                "update-ref",
                "-d",
                "--end-of-options",
                &full,
                &oid.to_string(),
            ])
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(oid)
    }
}

/// The message and tagger of the tag object `id`, or `None` if `id` is not a tag object.
fn annotation(
    repo: &gix::Repository,
    id: gix::ObjectId,
) -> Result<Option<TagAnnotation>, GitError> {
    let object = repo
        .find_object(id)
        .map_err(|error| GitError::gix(format!("cannot read {id}"), error))?;
    let Ok(tag) = object.try_into_tag() else {
        return Ok(None);
    };
    let decoded = tag
        .decode()
        .map_err(|error| GitError::gix(format!("cannot parse tag {id}"), error))?;
    let tagger = decoded
        .tagger()
        .map_err(|error| GitError::gix(format!("cannot parse the tagger of {id}"), error))?
        .map(|signature| {
            let time = signature.time().unwrap_or_default();
            Signature {
                name: signature.name.to_owned(),
                email: signature.email.to_owned(),
                time: time.seconds,
                offset_seconds: time.offset,
            }
        });
    Ok(Some(TagAnnotation {
        message: decoded.message.to_owned(),
        tagger,
    }))
}
