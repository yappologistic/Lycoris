//! Measurement (opt-in): intraline on two long minified lines tokenizes both before the
//! cell cap applies. The module promises linear cost; this shows what that costs for
//! megabyte lines.

use std::time::Instant;

use lycoris_diff::intraline;

#[test]
#[ignore = "measurement"]
fn intraline_on_megabyte_lines_stays_linear() {
    for size in [64 * 1024, 1024 * 1024] {
        let old: String = (0..)
            .map(|i| format!("a{i}=b{i}+c;"))
            .take_while({
                let mut length = 0;
                move |piece: &String| {
                    length += piece.len();
                    length <= size
                }
            })
            .collect();
        let new = old.replacen("a7=", "a7x=", 1).replace("c;a9", "d;a9");
        let started = Instant::now();
        let (old_ranges, new_ranges) = intraline(old.as_bytes(), new.as_bytes());
        let took = started.elapsed();
        eprintln!(
            "intraline over two {} byte lines: {took:?} ({} / {} ranges)",
            old.len(),
            old_ranges.len(),
            new_ranges.len()
        );
        assert!(took.as_millis() < 500, "{took:?}");
    }
}
