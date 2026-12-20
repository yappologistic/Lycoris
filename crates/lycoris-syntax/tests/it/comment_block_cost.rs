//! Measurement (opt-in): highlighting the largest code block a GitHub comment can hold
//! (65,536 characters), as Markdown fences are highlighted with no byte cap.

use std::time::Instant;

use lycoris_syntax::{Language, highlight};

#[test]
#[ignore = "measurement"]
fn a_comment_sized_code_block_highlights_quickly() {
    let statement = "function f(a,b){return a.map(x=>x*2).filter(Boolean).join(\",\")}";
    let lines: String =
        std::iter::repeat_n(format!("{statement}\n"), 65_000 / (statement.len() + 1)).collect();
    let minified: String = std::iter::repeat_n(statement, 65_000 / statement.len()).collect();
    let nested = format!("{}{}", "[".repeat(32_000), "]".repeat(32_000));
    for (name, source) in [
        ("lines", lines),
        ("minified", minified),
        ("nested brackets", nested),
    ] {
        let started = Instant::now();
        let spans = highlight(Language::JavaScript, source.as_bytes());
        eprintln!(
            "JavaScript {name}, {} bytes: {:?} ({} spans)",
            source.len(),
            started.elapsed(),
            spans.len()
        );
    }
}
