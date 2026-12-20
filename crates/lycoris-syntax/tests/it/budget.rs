//! Highlighting time for a 5,000-line Rust file and a 10,000-line C file.
//!
//! The design budget is 20 ms. On the reference laptop (i7-11800H, release build,
//! 2026-12-04) tree-sitter alone needs about 45 ms to parse 5,400 lines (184 KB) of Rust and
//! the whole highlight about 90 ms, so the budget cannot be met by any tree-sitter
//! highlighter. The views never wait for it:
//! they paint plain text at once and highlight on a background task. This check guards
//! against regressions (an accidental quadratic step) with a ceiling of 150 ms.
//!
//! Timing depends on the machine and its load, so the check is ignored by default; run it
//! with `cargo nextest run -p lycoris-syntax --run-ignored only`.

use std::time::{Duration, Instant};

use lycoris_syntax::{Language, highlight};

/// About 5,000 lines of varied, realistic Rust.
fn five_thousand_lines() -> String {
    let unit = include_str!("../../src/language.rs");
    let lines = unit.lines().count();
    let mut source = String::new();
    for _ in 0..5_000_usize.div_ceil(lines) {
        source.push_str(unit);
    }
    source
}

#[test]
#[ignore = "timing; run explicitly on an idle machine"]
fn a_five_thousand_line_rust_file_highlights_within_150_ms() {
    let source = five_thousand_lines();
    assert!(source.lines().count() >= 5_000);
    // The first call compiles the queries once per process; it is not part of the budget.
    let spans = highlight(Language::Rust, source.as_bytes());
    assert!(spans.len() > 10_000);

    let mut runs: Vec<Duration> = (0..7)
        .map(|_| {
            let start = Instant::now();
            let spans = highlight(Language::Rust, source.as_bytes());
            let elapsed = start.elapsed();
            assert_ne!(spans, [] as [lycoris_syntax::Span; 0]);
            elapsed
        })
        .collect();
    runs.sort_unstable();
    let median = runs[runs.len() / 2];
    println!(
        "5k-line Rust file: median {median:?} over {} runs",
        runs.len()
    );
    assert!(median <= Duration::from_millis(150), "median {median:?}");
}

/// A realistic stretch of C: includes, macros, a struct, a hash table with comments,
/// strings, character literals, pointers and control flow.
const C_UNIT: &str = r#"#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "table.h"

#define TABLE_GROWTH 2
#define HASH_SEED 0x9e3779b9u
#define MIN(a, b) ((a) < (b) ? (a) : (b))

/* One bucket of the open-addressing table. */
struct entry {
    const char *key;
    size_t len;
    void *value;
    unsigned hash;
};

typedef struct table {
    struct entry *entries;
    size_t count;
    size_t capacity;
} table_t;

/// FNV-style hash of `len` bytes of `key`.
static unsigned hash_bytes(const char *key, size_t len) {
    unsigned hash = HASH_SEED;
    for (size_t i = 0; i < len; i++) {
        hash ^= (unsigned char)key[i];
        hash *= 16777619u;
    }
    return hash;
}

static int table_grow(table_t *table) {
    size_t capacity = table->capacity ? table->capacity * TABLE_GROWTH : 16;
    struct entry *entries = calloc(capacity, sizeof *entries);
    if (entries == NULL) {
        fprintf(stderr, "table: out of memory (%zu entries)\n", capacity);
        return -1;
    }
    for (size_t i = 0; i < table->capacity; i++) {
        struct entry *old = &table->entries[i];
        if (old->key == NULL) continue;
        size_t slot = old->hash & (capacity - 1);
        while (entries[slot].key != NULL) slot = (slot + 1) & (capacity - 1);
        entries[slot] = *old;
    }
    free(table->entries);
    table->entries = entries;
    table->capacity = capacity;
    return 0;
}

int table_put(table_t *table, const char *key, void *value) {
    if (table->count * 4 >= table->capacity * 3 && table_grow(table) != 0) {
        return -1; // could not grow
    }
    size_t len = strlen(key);
    unsigned hash = hash_bytes(key, len);
    size_t slot = hash & (table->capacity - 1);
    for (;;) {
        struct entry *entry = &table->entries[slot];
        if (entry->key == NULL) {
            *entry = (struct entry){ .key = key, .len = len, .value = value, .hash = hash };
            table->count++;
            return 1;
        }
        if (entry->hash == hash && entry->len == len && memcmp(entry->key, key, len) == 0) {
            entry->value = value;
            return 0;
        }
        slot = (slot + 1) & (table->capacity - 1);
    }
}

char separator(int style) {
    switch (style) {
    case 0: return ',';
    case 1: return '\t';
    default: return ' ';
    }
}
"#;

/// The speed budget is 150 ms for 5,000 lines, 30 µs a line; a 10,000-line C file gets twice
/// that. C's grammar is smaller than Rust's, so this guards the new grammars' queries (an
/// expensive predicate on every identifier would show here) as much as the parser.
#[test]
#[ignore = "timing; run explicitly on an idle machine"]
fn a_ten_thousand_line_c_file_highlights_within_300_ms() {
    let lines = C_UNIT.lines().count();
    let units = 10_000_usize.div_ceil(lines);
    let source = C_UNIT.repeat(units);
    assert!(source.lines().count() >= 10_000);
    // Every copy is highlighted like the first: nothing gives up part way.
    let per_unit = highlight(Language::C, C_UNIT.as_bytes()).len();
    let spans = highlight(Language::C, source.as_bytes());
    assert_eq!(spans.len(), per_unit * units);

    let mut runs: Vec<Duration> = (0..7)
        .map(|_| {
            let start = Instant::now();
            let spans = highlight(Language::C, source.as_bytes());
            let elapsed = start.elapsed();
            assert_ne!(spans, [] as [lycoris_syntax::Span; 0]);
            elapsed
        })
        .collect();
    runs.sort_unstable();
    let median = runs[runs.len() / 2];
    println!(
        "10k-line C file ({} lines): median {median:?} over {} runs",
        source.lines().count(),
        runs.len()
    );
    assert!(median <= Duration::from_millis(300), "median {median:?}");
}
