//! Deeply nested groups, fractions, roots, scripts and delimiters in math never abort.
//!
//! Bodies are rendered on a GPUI background worker: a `std::thread` with Rust's default
//! 2 MiB stack. A stack overflow aborts the whole process, so a returning call is the
//! assertion.

use lycoris_markdown::math::{MAX_TEX_LEN, render};

const WORKER_STACK: usize = 2 * 1024 * 1024;

fn on_worker<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

/// Gap check: TeX groups nested as deep as `MAX_TEX_LEN` allows (2,047 in 4 KiB).
#[test]
fn deeply_nested_groups_in_math_do_not_abort() {
    let depth = (MAX_TEX_LEN - 2) / 2;
    let tex = format!("{}x{}", "{".repeat(depth), "}".repeat(depth));
    let _ = on_worker(move || render(&tex, true).is_ok());
}

/// Gap check: nested fractions, each level a parser call and a layout box.
#[test]
fn deeply_nested_fractions_in_math_do_not_abort() {
    let depth = (MAX_TEX_LEN - 1) / 10;
    let tex = format!("{}x{}", "\\frac{".repeat(depth), "}{y}".repeat(depth));
    let _ = on_worker(move || render(&tex, true).is_ok());
}

/// Gap check: nested square roots and a long chain of superscripts.
#[test]
fn deeply_nested_roots_and_scripts_in_math_do_not_abort() {
    let depth = (MAX_TEX_LEN - 1) / 7;
    let tex = format!("{}x{}", "\\sqrt{".repeat(depth), "}".repeat(depth));
    let _ = on_worker(move || render(&tex, true).is_ok());
    let tex =
        format!("{}x", "a^{".repeat((MAX_TEX_LEN - 1) / 4)) + &"}".repeat((MAX_TEX_LEN - 1) / 4);
    let tex = tex.chars().take(MAX_TEX_LEN).collect::<String>();
    let _ = on_worker(move || render(&tex, true).is_ok());
}

/// Gap check: `\left(` … `\right)` pairs nested deeply (delimiter sizing walks the content).
#[test]
fn deeply_nested_delimiters_in_math_do_not_abort() {
    let depth = (MAX_TEX_LEN - 1) / 14;
    let tex = format!("{}x{}", "\\left(".repeat(depth), "\\right)".repeat(depth));
    let _ = on_worker(move || render(&tex, true).is_ok());
}
