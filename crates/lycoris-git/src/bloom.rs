//! Changed-path Bloom filter reader (`BIDX` and `BDAT` chunks of git's commit-graph).
//!
//! `gix-commitgraph` does not expose `BIDX`/`BDAT` chunks, so this module parses them
//! directly (safe Rust, zero `unsafe`) from the same files a [`gix::commitgraph::Graph`]
//! opened: the single `objects/info/commit-graph` when it exists (git and gix prefer it),
//! else the split chain `objects/info/commit-graphs/commit-graph-chain`. Positions must
//! line up with the graph's, so every layer's commit count and its first and last commit
//! ids are checked against the graph; a leftover chain next to a single file, or a
//! concurrent `git commit-graph write`, makes [`BloomChain::open`] give up instead.
//!
//! # Soundness invariants (zero false negatives)
//!
//! A Bloom filter records only the paths modified between a commit and its **first parent**
//! (or the empty tree for a root commit). [`BloomChain::maybe_changed`] returns `false` only
//! when it is mathematically certain the commit is TREESAME to its first parent at that path:
//!
//! - **Empty slice (`len == 0`)**: filter was not computed (e.g. `--max-new-filters`).
//!   Returns `true` (*maybe*).
//! - **Single `0xff` byte**: commit exceeded `max_changed_paths` (truncated filter).
//!   Returns `true` (*maybe*).
//! - **Single `0x00` byte**: commit changed zero paths relative to its first parent.
//!   Returns `false` (*definitely unchanged*).
//! - **Layer without `BIDX`/`BDAT`** (mixed chain where a newer layer omitted
//!   `--changed-paths`) or unsupported hash version: returns `true` (*maybe*) for that layer
//!   while still accelerating all covered layers.
//! - **Hash version 1 with non-ASCII path (`byte >= 0x80`)**: git < 2.45 hashed signed
//!   `char`s, which differs across platforms; git ≥ 2.45 refuses to trust v1 filters for
//!   non-ASCII paths. We do the same and return `true` (*maybe*).
//!
//! # Threading
//!
//! Immutable after [`BloomChain::open`]; `Send + Sync`.

use std::path::{Path, PathBuf};

use bstr::ByteSlice as _;
use gix::objs::Find as _;

/// First Murmur3 seed in git's `bloom.c` (`BLOOM_SEED_1`).
const SEED_1: u32 = 0x293a_e76f;
/// Second Murmur3 seed in git's `bloom.c` (`BLOOM_SEED_2`).
const SEED_2: u32 = 0x7e64_6e2c;

/// Pre-hashed keys for one path (every directory prefix plus the path itself), ready to
/// probe many commits without re-hashing.
#[derive(Clone, Debug)]
pub(crate) struct BloomKey {
    /// `(h0, h1)` Murmur3-32 hash pairs (v2 / unsigned bytes, identical to v1 for ASCII).
    hashes: Vec<(u32, u32)>,
    /// Whether any byte in the normalized path has its high bit set (`>= 0x80`).
    /// Version-1 layers are never trusted when this is `true`.
    non_ascii: bool,
}

impl BloomKey {
    /// Builds the Bloom probe keys for `path` (trimmed of leading/trailing `/`, hashing
    /// every directory prefix plus the path itself, matching git's `fill_bloom_key`).
    pub(crate) fn new(path: &[u8]) -> BloomKey {
        let trimmed = path.trim_with(|c| c == '/');
        if trimmed.is_empty() {
            return BloomKey {
                hashes: Vec::new(),
                non_ascii: false,
            };
        }
        let non_ascii = trimmed.iter().any(|&b| b >= 0x80);
        let mut hashes = Vec::new();
        for (index, &byte) in trimmed.iter().enumerate() {
            if byte == b'/'
                && let Some(prefix) = trimmed.get(..index)
                && !prefix.is_empty()
            {
                hashes.push((murmur3_v2(SEED_1, prefix), murmur3_v2(SEED_2, prefix)));
            }
        }
        hashes.push((murmur3_v2(SEED_1, trimmed), murmur3_v2(SEED_2, trimmed)));
        BloomKey { hashes, non_ascii }
    }
}

/// One layer of a commit-graph chain (or the single file).
struct Layer {
    /// Number of commits in this layer (from `OIDF[255]`).
    num_commits: u32,
    /// Parsed `BIDX`/`BDAT`, or `None` if this layer lacks valid Bloom chunks (all commits
    /// in this layer then answer *maybe*).
    bloom: Option<LayerBloom>,
}

struct LayerBloom {
    hash_version: u32,
    num_hashes: u32,
    /// Cumulative end offsets into `bdat`, length == `num_commits`.
    bidx: Vec<u32>,
    /// Raw filter bytes (after the 12-byte `BDAT` header).
    bdat: Vec<u8>,
}

/// Changed-path Bloom filters aligned 1:1 with a [`gix::commitgraph::Graph`]'s positions.
pub(crate) struct BloomChain {
    layers: Vec<Layer>,
    total_commits: u32,
}

impl BloomChain {
    /// Opens the Bloom filters for `repo`'s commit-graph, matching `graph.num_commits()`.
    ///
    /// Returns `None` if no layer has usable Bloom filters, if the commit-graph files cannot
    /// be read, or if their commits do not line up with `graph`'s (a different file set, or
    /// a concurrent rewrite).
    pub(crate) fn open(
        repo: &gix::Repository,
        graph: &gix::commitgraph::Graph,
    ) -> Option<BloomChain> {
        let info = repo.common_dir().join("objects").join("info");
        let single = info.join("commit-graph");
        // The same choice as git's `read_commit_graph_one` and gix's `from_info_dir`: the
        // single file first, the chain only without one.
        let files: Vec<PathBuf> = if single.is_file() {
            vec![single]
        } else {
            let chain_path = info.join("commit-graphs").join("commit-graph-chain");
            let text = std::fs::read_to_string(&chain_path).ok()?;
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(|hash| {
                    info.join("commit-graphs")
                        .join(format!("graph-{hash}.graph"))
                })
                .collect()
        };
        if files.is_empty() {
            return None;
        }
        let mut layers = Vec::with_capacity(files.len());
        let mut total_commits = 0_u32;
        let mut any_bloom = false;
        for file in files {
            let (layer, ends) = parse_layer(&file)?;
            if layer.bloom.is_some() {
                any_bloom = true;
            }
            let base = total_commits;
            total_commits = total_commits.checked_add(layer.num_commits)?;
            if total_commits > graph.num_commits() {
                return None;
            }
            if let Some((first, last)) = ends {
                let last_pos = total_commits.checked_sub(1)?;
                let at = |pos: u32| graph.id_at(gix::commitgraph::Position(pos)).as_bytes();
                if at(base) != first.as_slice() || at(last_pos) != last.as_slice() {
                    return None;
                }
            }
            layers.push(layer);
        }
        if !any_bloom || total_commits != graph.num_commits() {
            return None;
        }
        Some(BloomChain {
            layers,
            total_commits,
        })
    }

    /// Whether commit at graph position `pos` *may* have changed `key` relative to its first
    /// parent (or empty tree for a root commit).
    ///
    /// Returns `true` (*maybe*) for any position outside the graph, any layer without Bloom
    /// filters, any uncomputed (`len == 0`) or truncated (`[0xff]`) filter, or a v1 filter
    /// probed with a non-ASCII path. Returns `false` only when guaranteed unchanged.
    pub(crate) fn maybe_changed(&self, mut pos: u32, key: &BloomKey) -> bool {
        if pos >= self.total_commits || key.hashes.is_empty() {
            return true;
        }
        for layer in &self.layers {
            if pos < layer.num_commits {
                let Some(bloom) = &layer.bloom else {
                    return true;
                };
                let Ok(index) = usize::try_from(pos) else {
                    return true;
                };
                return probe_layer(bloom, index, key);
            }
            pos -= layer.num_commits;
        }
        true
    }
}

/// Probes one layer's Bloom filter at local index `index`.
fn probe_layer(bloom: &LayerBloom, index: usize, key: &BloomKey) -> bool {
    if bloom.hash_version == 1 && key.non_ascii {
        return true;
    }
    let Some(&end_u32) = bloom.bidx.get(index) else {
        return true;
    };
    let start = if index == 0 {
        0
    } else {
        match bloom.bidx.get(index - 1) {
            Some(&s) => match usize::try_from(s) {
                Ok(start) => start,
                Err(_) => return true,
            },
            None => return true,
        }
    };
    let Ok(end) = usize::try_from(end_u32) else {
        return true;
    };
    if start > end || end > bloom.bdat.len() {
        return true;
    }
    let Some(slice) = bloom.bdat.get(start..end) else {
        return true;
    };
    // Empty filter means "not computed" (e.g. --max-new-filters): must treat as maybe.
    if slice.is_empty() {
        return true;
    }
    // Single 0x00 byte = zero paths changed; single 0xff byte = truncated (> max_changed_paths).
    if slice.len() == 1 {
        return !matches!(slice.first().copied(), Some(0x00));
    }
    let Some(bits) = slice
        .len()
        .checked_mul(8)
        .and_then(|b| u32::try_from(b).ok())
    else {
        return true;
    };
    if bits == 0 {
        return true;
    }
    for &(h0, h1) in &key.hashes {
        for i in 0..bloom.num_hashes {
            let bit = h0.wrapping_add(i.wrapping_mul(h1)) % bits;
            let Ok(byte_idx) = usize::try_from(bit / 8) else {
                return true;
            };
            let mask = 1_u8 << (bit % 8);
            match slice.get(byte_idx) {
                Some(&byte) if byte & mask == 0 => return false,
                Some(_) => {}
                None => return true,
            }
        }
    }
    true
}

/// The first and last commit ids of a layer (`OIDL`), to check it lines up with the graph.
type LayerEnds = Option<(Vec<u8>, Vec<u8>)>;

/// Parses one commit-graph file's `OIDF` commit count, the first and last ids of its `OIDL`
/// (none for an empty layer) and its optional `BIDX`/`BDAT` chunks.
fn parse_layer(path: &Path) -> Option<(Layer, LayerEnds)> {
    let data = std::fs::read(path).ok()?;
    // Header: 4-byte magic ("CGPH"), 1-byte version (1), 1-byte hash version,
    // 1-byte num_chunks, 1-byte base_graph_count.
    if data.len() < 8 || data.get(0..4)? != b"CGPH" || *data.get(4)? != 1 {
        return None;
    }
    let num_chunks = usize::from(*data.get(6)?);
    // Chunk TOC has (num_chunks + 1) entries of 12 bytes each (including terminating sentinel).
    let toc_end = 8_usize.checked_add(num_chunks.checked_add(1)?.checked_mul(12)?)?;
    if toc_end > data.len() {
        return None;
    }
    let hash_len = match *data.get(5)? {
        1 => 20_usize,
        2 => 32,
        _ => return None,
    };
    let mut oidf_range = None;
    let mut oidl_range = None;
    let mut bidx_range = None;
    let mut bdat_range = None;
    for i in 0..num_chunks {
        let off = 8 + i * 12;
        let id = data.get(off..off + 4)?;
        let start = usize::try_from(u64::from_be_bytes(
            data.get(off + 4..off + 12)?.try_into().ok()?,
        ))
        .ok()?;
        let end = usize::try_from(u64::from_be_bytes(
            data.get(off + 16..off + 24)?.try_into().ok()?,
        ))
        .ok()?;
        if start > end || end > data.len() {
            return None;
        }
        match id {
            b"OIDF" => oidf_range = Some(start..end),
            b"OIDL" => oidl_range = Some(start..end),
            b"BIDX" => bidx_range = Some(start..end),
            b"BDAT" => bdat_range = Some(start..end),
            _ => {}
        }
    }
    let oidf = data.get(oidf_range?)?;
    if oidf.len() < 256 * 4 {
        return None;
    }
    let num_commits = u32::from_be_bytes(oidf.get(255 * 4..256 * 4)?.try_into().ok()?);
    let oidl = data.get(oidl_range?)?;
    if oidl.len() != usize::try_from(num_commits).ok()?.checked_mul(hash_len)? {
        return None;
    }
    let ends = (num_commits > 0).then(|| {
        let first = oidl.get(..hash_len).unwrap_or_default().to_vec();
        let last = oidl
            .get(oidl.len().saturating_sub(hash_len)..)
            .unwrap_or_default()
            .to_vec();
        (first, last)
    });

    let bloom = parse_bloom_chunks(&data, num_commits, bidx_range, bdat_range);
    Some((Layer { num_commits, bloom }, ends))
}

fn parse_bloom_chunks(
    data: &[u8],
    num_commits: u32,
    bidx_range: Option<std::ops::Range<usize>>,
    bdat_range: Option<std::ops::Range<usize>>,
) -> Option<LayerBloom> {
    let bidx_raw = data.get(bidx_range?)?;
    let bdat_raw = data.get(bdat_range?)?;
    let expected_bidx = usize::try_from(num_commits).ok()?.checked_mul(4)?;
    if bidx_raw.len() != expected_bidx || bdat_raw.len() < 12 {
        return None;
    }
    let hash_version = u32::from_be_bytes(bdat_raw.get(0..4)?.try_into().ok()?);
    let num_hashes = u32::from_be_bytes(bdat_raw.get(4..8)?.try_into().ok()?);
    if !matches!(hash_version, 1 | 2) || num_hashes == 0 {
        return None;
    }
    let (chunks, rem) = bidx_raw.as_chunks::<4>();
    if !rem.is_empty() {
        return None;
    }
    let bidx: Vec<u32> = chunks.iter().map(|c| u32::from_be_bytes(*c)).collect();
    let bdat = bdat_raw.get(12..)?.to_vec();
    Some(LayerBloom {
        hash_version,
        num_hashes,
        bidx,
        bdat,
    })
}

/// Murmur3-32 with unsigned byte reads (git Bloom hash version 2; identical to version 1 for
/// all ASCII bytes `< 0x80`).
fn murmur3_v2(seed: u32, data: &[u8]) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut hash = seed;
    let (chunks, rem) = data.as_chunks::<4>();
    for chunk in chunks {
        let mut k = u32::from_le_bytes(*chunk);
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= k;
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    let mut k1 = 0_u32;
    if let Some(&b2) = rem.get(2) {
        k1 ^= u32::from(b2) << 16;
    }
    if let Some(&b1) = rem.get(1) {
        k1 ^= u32::from(b1) << 8;
    }
    if let Some(&b0) = rem.first() {
        k1 ^= u32::from(b0);
        k1 = k1.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= k1;
    }
    hash ^= u32::try_from(data.len()).unwrap_or(u32::MAX);
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85eb_ca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^= hash >> 16;
    hash
}

/// Looks up `path` in `tree` (using `odb`), returning its `(kind, id)` if present.
/// Comparing both `kind` (file/executable/symlink/commit/tree) and `id` matches git's
/// TREESAME check (so a `chmod +x` change is detected, not missed).
pub(crate) fn tree_entry(
    odb: &gix::OdbHandle,
    object_hash: gix::hash::Kind,
    root_tree: gix::ObjectId,
    path: &[u8],
    buffer: &mut Vec<u8>,
) -> Option<(gix::objs::tree::EntryKind, gix::ObjectId)> {
    let trimmed = path.trim_with(|c| c == '/');
    if trimmed.is_empty() {
        return Some((gix::objs::tree::EntryKind::Tree, root_tree));
    }
    let mut cur_tree = root_tree;
    let mut parts = trimmed
        .split(|&b| b == b'/')
        .filter(|p| !p.is_empty())
        .peekable();
    while let Some(component) = parts.next() {
        let data = odb.try_find(&cur_tree, buffer).ok()??;
        if data.kind != gix::object::Kind::Tree {
            return None;
        }
        let found = gix::objs::TreeRefIter::from_bytes(data.data, object_hash)
            .flatten()
            .find(|entry| entry.filename.as_bytes() == component)?;
        let kind = found.mode.kind();
        let oid = found.oid.to_owned();
        if parts.peek().is_none() {
            return Some((kind, oid));
        }
        if kind != gix::objs::tree::EntryKind::Tree {
            return None;
        }
        cur_tree = oid;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_filter_is_maybe_zero_is_false_ff_is_maybe() {
        let key = BloomKey::new(b"src/main.rs");
        let bloom = LayerBloom {
            hash_version: 2,
            num_hashes: 7,
            bidx: vec![0, 1, 2],
            bdat: vec![0x00, 0xff],
        };
        assert!(probe_layer(&bloom, 0, &key), "zero-length filter = maybe");
        assert!(!probe_layer(&bloom, 1, &key), "[0x00] = unchanged");
        assert!(probe_layer(&bloom, 2, &key), "[0xff] = truncated = maybe");
    }

    #[test]
    fn v1_filter_with_non_ascii_path_always_returns_maybe() {
        let ascii = BloomKey::new(b"src/a.rs");
        let non_ascii = BloomKey::new("src/café.rs".as_bytes());
        let bloom = LayerBloom {
            hash_version: 1,
            num_hashes: 7,
            bidx: vec![1],
            bdat: vec![0x00],
        };
        assert!(!probe_layer(&bloom, 0, &ascii));
        assert!(probe_layer(&bloom, 0, &non_ascii));
    }

    #[test]
    fn murmur3_matches_git_test_vectors() {
        // Known git t0095 / bloom.c Murmur3-32 vectors (seed = 0).
        assert_eq!(murmur3_v2(0, b""), 0);
        assert_eq!(murmur3_v2(0, b"a"), 0x3c25_69b2);
        assert_eq!(murmur3_v2(0, b"hello"), 0x248b_fa47);
    }
}
