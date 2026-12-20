//! What one element of an untrusted SVG makes `usvg` build again: the copies of a `use`, and
//! the content of every mask, clip path and filter it references, converted once per
//! reference.
//!
//! `usvg` builds a `use`'s target again for each `use`, and converts a mask, clip path or
//! filter again for every element that references it unless its units are all
//! `userSpaceOnUse` (the default `maskUnits` is `objectBoundingBox`); a mask's content may
//! reference another mask. So ten copies of ten copies of ten rectangles are a thousand
//! rectangles without any `use` (30 per level over four levels, an 8 KB document, aborted
//! the process at 3 GB). [`Expansion::of`] adds up, before anything is built, every element
//! `usvg` would build: each element once, plus for each reference everything its target
//! builds (the largest of the elements sharing that id, whichever `usvg` picks), whatever
//! the units, so a cached mask is counted as if it were not. A reference cycle, or an
//! `image` inside anything referenced (`usvg` parses an embedded SVG again for each copy),
//! refuses the image.
//!
//! References are read the way `usvg` 0.49 reads them, or more widely:
//!
//! - a `use` links with its unprefixed `href` when it has one, else `xlink:href`
//!   ([`use_target`]); the check is stricter than `usvg` and accepts only the exact form
//!   `#id` of an element that exists, never both attributes;
//! - every `url(…)` in any attribute of an element, its `style` attribute included, counts
//!   as a reference when it names a `mask`, `clipPath` or `filter` ([`url_ids`] reads the
//!   id as `svgtypes` does: spaces and quotes around it allowed).
//!
//! Style sheets cannot add references: `style::sheet` drops those declarations.
//!
//! # Threading
//!
//! Pure functions over a parsed document; run on the background executor.

use std::collections::HashMap;

use usvg::roxmltree::{Document, Node};

use super::XLINK_NAMESPACE;

/// The elements an element may reference whose content `usvg` converts per reference.
const CONVERTED_PER_REFERENCE: &[&str] = &["mask", "clipPath", "filter"];

/// The elements of a document by id; several may share one.
pub(super) type Ids<'a, 'input> = HashMap<&'a str, Vec<Node<'a, 'input>>>;

/// Why a `use` refuses the image.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BadLink {
    /// It has both `href` and `xlink:href`.
    Both,
    /// Its link is not exactly `#id`.
    NotAnId,
    /// No element has the id it names.
    Missing,
}

/// The id a `use` links to, `None` when it has no link (it draws nothing), or why its link
/// refuses the image (module docs).
pub(super) fn use_target<'a>(
    node: Node<'a, '_>,
    ids: &Ids<'_, '_>,
) -> Result<Option<&'a str>, BadLink> {
    let plain = node
        .attributes()
        .find(|attribute| attribute.name() == "href" && attribute.namespace().is_none());
    let xlink = node.attributes().find(|attribute| {
        attribute.name() == "href" && attribute.namespace() == Some(XLINK_NAMESPACE)
    });
    let value = match (plain, xlink) {
        (Some(_), Some(_)) => return Err(BadLink::Both),
        (Some(link), None) | (None, Some(link)) => link.value(),
        (None, None) => return Ok(None),
    };
    let id = value
        .strip_prefix('#')
        .filter(|id| !id.is_empty() && !id.bytes().any(|byte| byte.is_ascii_whitespace()))
        .ok_or(BadLink::NotAnId)?;
    if ids.contains_key(id) {
        Ok(Some(id))
    } else {
        Err(BadLink::Missing)
    }
}

/// The ids of every `url(#id)` in `value`, read as `svgtypes` reads a functional IRI and
/// more leniently: spaces after `url(`, an optional quote, spaces, `#`, then the id up to a
/// space, `)` or the closing quote.
pub(super) fn url_ids(value: &str) -> impl Iterator<Item = &str> {
    value.match_indices("url(").filter_map(move |(at, _)| {
        let rest = value[at + 4..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let (quote, rest) = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => (
                Some(quote),
                rest[1..].trim_start_matches(|c: char| c.is_ascii_whitespace()),
            ),
            _ => (None, rest),
        };
        let rest = rest.strip_prefix('#')?;
        let end = match quote {
            Some(quote) => rest.find(quote),
            None => rest.find(|c: char| c.is_ascii_whitespace() || c == ')'),
        }
        .unwrap_or(rest.len());
        let id = rest[..end].trim_end();
        (!id.is_empty()).then_some(id)
    })
}

/// What a document builds once every reference is followed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Expansion {
    /// Elements built, copies and per-reference conversions included.
    pub(super) elements: u64,
}

/// An element's own result while walking: what it builds and whether an `image` is among it.
#[derive(Clone, Copy, Default)]
struct Built {
    elements: u64,
    image: bool,
}

/// Where an element is in the walk, once reached.
#[derive(Clone, Copy)]
enum Visit {
    Open,
    Done(Built),
}

impl Expansion {
    /// What `document` builds (module docs), or `None` for a reference cycle or an `image`
    /// inside referenced content. `ids` holds every element by id; every `use` has passed
    /// [`use_target`].
    pub(super) fn of(document: &Document<'_>, ids: &Ids<'_, '_>) -> Option<Expansion> {
        let mut visits: HashMap<usize, Visit> = HashMap::new();
        let index = |node: Node<'_, '_>| node.id().get_usize();
        let done = |visits: &HashMap<usize, Visit>, node: Node<'_, '_>| {
            if let Some(Visit::Done(built)) = visits.get(&index(node)) {
                Some(*built)
            } else {
                debug_assert!(false, "children and targets are walked first");
                None
            }
        };
        let mut stack = vec![(document.root_element(), false)];
        while let Some((node, finish)) = stack.pop() {
            if finish {
                let mut built = Built {
                    elements: 1,
                    image: is_svg(node, "image"),
                };
                for child in node.children().filter(Node::is_element) {
                    let inner = done(&visits, child)?;
                    built.elements = built.elements.saturating_add(inner.elements);
                    built.image |= inner.image;
                }
                for targets in references(node, ids) {
                    let mut largest = 0_u64;
                    for target in targets {
                        let inner = done(&visits, *target)?;
                        if inner.image {
                            tracing::debug!("an SVG image references an embedded image");
                            return None;
                        }
                        largest = largest.max(inner.elements);
                    }
                    built.elements = built.elements.saturating_add(largest);
                }
                visits.insert(index(node), Visit::Done(built));
                continue;
            }
            if visits.contains_key(&index(node)) {
                continue;
            }
            visits.insert(index(node), Visit::Open);
            stack.push((node, true));
            let children = node.children().filter(Node::is_element);
            let targets = references(node, ids).flatten().copied();
            for next in children.chain(targets) {
                match visits.get(&index(next)) {
                    None => stack.push((next, false)),
                    Some(Visit::Open) => {
                        tracing::debug!("an SVG image has a reference cycle");
                        return None;
                    }
                    Some(Visit::Done(_)) => {}
                }
            }
        }
        let root = done(&visits, document.root_element())?;
        Some(Expansion {
            elements: root.elements,
        })
    }
}

/// The elements each reference of `node` may resolve to: its `use` target, and each mask,
/// clip path or filter a `url(…)` in its attributes names.
fn references<'a, 'b, 'input>(
    node: Node<'a, 'input>,
    ids: &'b Ids<'a, 'input>,
) -> impl Iterator<Item = &'b [Node<'a, 'input>]> {
    let copied = is_svg(node, "use")
        .then(|| use_target(node, ids).ok().flatten())
        .flatten()
        .and_then(|id| ids.get(id))
        .map(Vec::as_slice);
    let converted = node
        .attributes()
        .flat_map(|attribute| url_ids(attribute.value()))
        .filter_map(|id| ids.get(id))
        .filter(|targets| {
            targets.iter().any(|target| {
                CONVERTED_PER_REFERENCE
                    .iter()
                    .any(|name| is_svg(*target, name))
            })
        })
        .map(Vec::as_slice);
    copied.into_iter().chain(converted)
}

/// Whether `node` is the SVG element `name`: in the SVG namespace or in none, as `usvg`
/// reads it.
pub(super) fn is_svg(node: Node<'_, '_>, name: &str) -> bool {
    node.tag_name().name() == name && super::is_svg_namespace(node.tag_name().namespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_ids_are_read_as_svgtypes_reads_them() {
        let ids: Vec<&str> =
            url_ids("url(#a) url( #b ) url(' #c ') url(\"#d\") url(e) url(#)").collect();
        assert_eq!(ids, ["a", "b", "c", "d"]);
        let ids: Vec<&str> = url_ids("blur(2px) url(#f)").collect();
        assert_eq!(ids, ["f"]);
    }
}
