//! TeX rendering: real formulas become outlines with sane metrics, and everything else is a
//! clean error so the view can show the source instead.

use lycoris_markdown::math::{MAX_TEX_LEN, MathError, render};

/// Formulas from GitHub's math documentation and typical pull request bodies.
const FORMULAS: &[&str] = &[
    r"\sqrt{3x-1}+(1+x)^2",
    r"\left( \sum_{k=1}^n a_k b_k \right)^2 \leq \left( \sum_{k=1}^n a_k^2 \right) \left( \sum_{k=1}^n b_k^2 \right)",
    r"\frac{1}{2}",
    r"\int_0^1 f(x)\,dx",
    r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}",
    r"\begin{aligned} x &= 1 \\ y &= 2 \end{aligned}",
    r"\mathbb{R}^n \to \mathcal{O}(n \log n)",
    r"e^{i\pi} + 1 = 0",
    r"\text{if } x > 0",
    r"\hat{x}\ \vec{v}\ \overline{AB}",
];

#[test]
fn every_formula_renders_with_positive_metrics() {
    for tex in FORMULAS {
        for display in [false, true] {
            let image = render(tex, display).unwrap_or_else(|e| panic!("{tex}: {e}"));
            assert!(image.width > 0.0, "{tex}");
            assert!(image.height + image.depth > 0.0, "{tex}");
            assert!(image.svg.starts_with("<svg"), "{tex}");
            assert!(image.svg.contains("<path d=\"M"), "{tex} draws outlines");
        }
    }
}

#[test]
fn display_style_is_taller_than_text_style() {
    let text = render(r"\sum_{k=1}^n k", false).unwrap();
    let display = render(r"\sum_{k=1}^n k", true).unwrap();
    assert!(
        display.height + display.depth > text.height + text.depth,
        "display style stacks the limits"
    );
}

#[test]
fn a_letter_sits_on_the_baseline() {
    let x = render("x", false).unwrap();
    assert!(x.depth < 0.05, "x has no descender: depth {}", x.depth);
    assert!((0.3..0.6).contains(&x.height), "x height {}", x.height);
    let y = render("y", false).unwrap();
    assert!(
        y.depth > 0.1,
        "y descends below the baseline: depth {}",
        y.depth
    );
}

#[test]
fn what_cannot_be_drawn_is_an_error() {
    assert_eq!(render("  ", false), Err(MathError::Empty));
    assert_eq!(
        render(&"x".repeat(MAX_TEX_LEN + 1), false),
        Err(MathError::TooLong)
    );
    assert!(matches!(
        render(r"\frac{1}{", false),
        Err(MathError::Syntax(_))
    ));
    assert!(matches!(
        render(r"\notacommand{x}", false),
        Err(MathError::Syntax(_))
    ));
    assert_eq!(
        render(r"\text{日本}", false),
        Err(MathError::Unsupported),
        "a glyph the KaTeX fonts lack fails instead of vanishing"
    );
}

/// Hostile and malformed input never panics (a panic aborts the release build).
#[test]
fn hostile_input_never_panics() {
    let nested = format!("{}x{}", "{".repeat(500), "}".repeat(500));
    let fractions = r"\frac{".repeat(200);
    let cases = [
        nested.as_str(),
        fractions.as_str(),
        r"\\\\\\",
        "}}}{{{",
        "$$",
        "^^^^",
        "_",
        r"\left(",
        r"\right)",
        r"\begin{matrix}",
        r"\end{matrix}",
        r"\begin{array}{|c|c|} a \hline",
        r"\def\a{\a}\a",
        r"\newcommand{\x}{\x\x}\x",
        r"\rule{100000em}{100000em}",
        r"\kern-99999em x",
        r"\sqrt[\sqrt[\sqrt[3]{x}]{x}]{x}",
        r"\color{red}{x}\colorbox{blue}{y}",
        "\u{0}\u{1}\u{FFFF}",
        r"\char`\x",
        r"\hdashline",
        r"\verb|x|",
        r"\href{javascript:alert(1)}{x}",
        r"x^{y^{z^{w^{v^{u^{t}}}}}}",
    ];
    for tex in cases {
        let _ = render(tex, false);
        let _ = render(tex, true);
    }
}
