//! Property test for HTML `<img>` dimension parsing.

use lycoris_markdown::{Block, Inline, parse};
use proptest::prelude::*;

fn first_image(doc: &lycoris_markdown::Document) -> Option<&lycoris_markdown::Image> {
    for block in &doc.blocks {
        if let Block::Paragraph(inlines) = block {
            for inline in inlines {
                if let Inline::Image(image) = inline {
                    return Some(image);
                }
            }
        }
    }
    None
}

fn dimension_string() -> impl Strategy<Value = String> {
    prop_oneof![
        (0u64..=10_000_000_000u64).prop_map(|n| n.to_string()),
        (0u32..=500u32).prop_map(|n| format!("{n}%")),
        (0u32..=2000u32, 0u32..=999u32).prop_map(|(w, f)| format!("{w}.{f}")),
        (0u32..=2000u32, 0u32..=999u32).prop_map(|(w, f)| format!("{w}.{f}%")),
        (0u32..=2000u32).prop_map(|n| format!("  {n}px  ")),
        "[-+ \t0-9.%pxemabc]{0,24}",
    ]
}

fn expected_dimension(raw: &str) -> (Option<u32>, Option<u8>) {
    let trimmed = raw.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let whole = &trimmed[..digits];
    if whole.is_empty() {
        return (None, None);
    }
    let rest = &trimmed[digits..];
    let rest = rest.strip_prefix('.').map_or(rest, |fraction| {
        fraction.trim_start_matches(|c: char| c.is_ascii_digit())
    });
    let number = whole.parse::<u32>().unwrap_or(u32::MAX);
    if number == 0 {
        return (None, None);
    }
    if rest.starts_with('%') {
        (None, Some(u8::try_from(number.min(100)).unwrap_or(100)))
    } else {
        (Some(number), None)
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Arbitrary HTML `<img>` `width`/`height` dimension strings never
    /// panic, enforce mutually exclusive `width` vs `width_percent`, keep non-zero pixels and
    /// `1..=100` percentages, and ignore `height` percentages.
    #[test]
    fn html_img_dimension_parsing_matches_spec(
        w in dimension_string(),
        h in dimension_string(),
    ) {
        let html = format!(
            "<img src=\"https://example.com/a.png\" width=\"{w}\" height=\"{h}\" alt=\"a\">"
        );
        let doc = parse(&html);
        let image = first_image(&doc).expect("valid <img> parses into Inline::Image");

        let (exp_w, exp_pct) = expected_dimension(&w);
        let (exp_h, _) = expected_dimension(&h);

        prop_assert_eq!(image.width, exp_w, "width attr `{}`", w);
        prop_assert_eq!(image.width_percent, exp_pct, "width_percent attr `{}`", w);
        prop_assert_eq!(image.height, exp_h, "height attr `{}`", h);
        prop_assert!(!(image.width.is_some() && image.width_percent.is_some()));
        if let Some(px) = image.width {
            prop_assert!(px >= 1);
        }
        if let Some(pct) = image.width_percent {
            prop_assert!((1..=100).contains(&pct));
        }
        if let Some(px) = image.height {
            prop_assert!(px >= 1);
        }
    }
}
