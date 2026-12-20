//! The render tree for each piece of GitHub-flavoured Markdown a pull request body uses.

use expect_test::{Expect, expect};
use lycoris_markdown::{Block, Destination, parse, toggle_task};

use crate::support::parsed;

fn check(markdown: &str, expected: &Expect) {
    expected.assert_eq(&parsed(markdown));
}

#[test]
fn headings_and_emphasis() {
    check(
        "# Title\n\nSome *emphasis*, **strong** and ~~struck~~ text.\nNext line  \nhard break\n\n\
         Setext heading\n---\n\n###### Six",
        &expect![[r#"
            h1: "Title"
            p: "Some " em["emphasis"] ", " strong["strong"] " and " del["struck"] " text." soft "Next line" hard "hard break"
            h2: "Setext heading"
            h6: "Six"
        "#]],
    );
}

#[test]
fn code_blocks_keep_the_language_from_the_info_string() {
    check(
        "```rust title=\"main.rs\"\nfn main() {}\n```\n\n```\nplain\n\n  indented\n```\n\n    \
         indented code\n\n```suggestion\nlet x = 1;\n```\n\nInline `code` too.",
        &expect![[r#"
            code rust:
              | fn main() {}
            code -:
              | plain
              | 
              |   indented
            code -:
              | indented code
            code suggestion:
              | let x = 1;
            p: "Inline " code("code") " too."
        "#]],
    );
}

#[test]
fn tables_pad_short_rows_and_keep_alignment() {
    check(
        "| Name | Size | Kind | Note |\n|:-----|-----:|:----:|------|\n| a.rs | 10 | **file** | |\n| b \
         |\n",
        &expect![[r#"
            table left right center none:
              header: "Name" | "Size" | "Kind" | "Note"
              row: "a.rs" | "10" | strong["file"] | 
              row: "b" |  |  | 
        "#]],
    );
}

#[test]
fn task_lists_and_ordered_lists() {
    check(
        "- [ ] write tests\n- [x] write code\n- plain item\n\n3. three\n4. four\n\n   continued\n",
        &expect![[r#"
            list bullet tight:
              - [ ]
                p: "write tests"
              - [x]
                p: "write code"
              -
                p: "plain item"
            list ordered from 3 loose:
              -
                p: "three"
              -
                p: "four"
                p: "continued"
        "#]],
    );
}

#[test]
fn autolinks_become_links_with_classified_destinations() {
    check(
        "See https://example.com/a?b=c, www.example.org and <https://example.net>. Mail \
         someone@example.com or [docs](docs/README.md \"Docs\").",
        &expect![[r#"
            p: "See " link(web https://example.com/a?b=c)["https://example.com/a?b=c"] ", " link(web http://www.example.org)["www.example.org"] " and " link(web https://example.net)["https://example.net"] ". Mail " link(other mailto:someone@example.com)["someone@example.com"] " or " link(other docs/README.md "Docs")["docs"] "."
        "#]],
    );
}

#[test]
fn footnotes_are_numbered_by_first_reference_and_unreferenced_ones_dropped() {
    check(
        "Second[^b] then first[^a] and second again[^b].\n\n[^a]: Note A.\n[^b]: Note B.\n[^unused]: \
         Never cited.",
        &expect![[r#"
            p: "Second" ^1(b) " then first" ^2(a) " and second again" ^1(b) "."
            footnote 1 (b):
              p: "Note B."
            footnote 2 (a):
              p: "Note A."
        "#]],
    );
}

#[test]
fn alerts_of_every_kind() {
    check(
        "> [!NOTE]\n> Useful.\n\n> [!TIP]\n> Optional.\n\n> [!IMPORTANT]\n> Needed.\n\n> \
         [!WARNING]\n> Careful.\n\n> [!CAUTION]\n> Risky.\n\n> [!WARNING] Before merging\n> Rebase first.\n\n> Just a quote.",
        &expect![[r#"
            alert Note:
              p: "Useful."
            alert Tip:
              p: "Optional."
            alert Important:
              p: "Needed."
            alert Warning:
              p: "Careful."
            alert Caution:
              p: "Risky."
            quote:
              p: "[!WARNING] Before merging" soft "Rebase first."
            quote:
              p: "Just a quote."
        "#]],
    );
}

#[test]
fn emoji_shortcodes_become_emoji_outside_code() {
    check(
        "Shipped :tada: and 🚀, and :not_an_emoji: too.",
        &expect![[r#"
            p: "Shipped 🎉 and 🚀, and :not_an_emoji: too."
        "#]],
    );
}

#[test]
fn mentions_and_references_are_recognized_outside_code_and_links() {
    check(
        "Thanks @octo-cat and @acme/core-team for #12 and acme/widgets#7.\n\n`@not #1` and \
         [see #3 by @someone](https://example.com) stay as they are.",
        &expect![[r#"
            p: "Thanks " @octo-cat " and " @acme/core-team " for " #12 " and " acme/widgets#7 "."
            p: code("@not #1") " and " link(web https://example.com)["see #3 by @someone"] " stay as they are."
        "#]],
    );
}

#[test]
fn allowed_html_is_interpreted_and_comments_are_dropped() {
    check(
        "<!-- Describe your change -->\n\n<details>\n<summary>Logs</summary>\n\n<script>alert(1)\
         </script>\n\nPress <kbd>Ctrl</kbd> <!-- hidden --> now.\n\n<!-- one --> <b>kept</b>\n",
        &expect![[r#"
            details: "Logs"
              p: "<script>alert(1)</script>"
              p: "Press " kbd["Ctrl"] "  now."
              p: strong["kept"]
        "#]],
    );
}

#[test]
fn images_keep_alt_text_and_source() {
    check(
        "![A *screenshot*](https://example.com/shot.png) and ![](./local.png)",
        &expect![[r#"
            p: image(web https://example.com/shot.png, "A screenshot") " and " image(other ./local.png, "")
        "#]],
    );
}

#[test]
fn math_keeps_its_tex_source() {
    check(
        "Inline $a^2$ and $`b_1`$.\n\n$$\nx = y\n$$\n\n```math\nz\n```",
        &expect![[r#"
            p: "Inline " math("a^2") " and " math("b_1") "."
            math: "x = y"
            math: "z"
        "#]],
    );
}

#[test]
fn nested_quotes_lists_and_rules() {
    check(
        "> outer\n>\n> - item\n>   > inner\n\n---\n\n1. one\n   - nested\n",
        &expect![[r#"
            quote:
              p: "outer"
              list bullet tight:
                -
                  p: "item"
                  quote:
                    p: "inner"
            rule
            list ordered from 1 tight:
              -
                p: "one"
                list bullet tight:
                  -
                    p: "nested"
        "#]],
    );
}

#[test]
fn only_absolute_http_and_https_destinations_are_web() {
    for url in [
        "http://a.example",
        "https://a.example/p?q#f",
        "HTTPS://A.EXAMPLE",
    ] {
        assert_eq!(Destination::new(url).web_url(), Some(url), "{url}");
    }
    for url in [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "mailto:a@example.com",
        "file:///etc/passwd",
        "//example.com",
        "docs/README.md",
        "#section",
        "https:",
        "https://",
        "https:example.com",
        "https://exa mple.com",
        "https://example.com/\u{0}",
        "",
    ] {
        assert_eq!(Destination::new(url).web_url(), None, "{url:?}");
        assert_eq!(Destination::new(url).as_str(), url);
    }
}

#[test]
fn any_input_parses() {
    for markdown in [
        "",
        "\n\n",
        "|",
        "> [!",
        "```",
        "[^",
        "<!--",
        "@",
        "#",
        "* * *\n- [ ]",
    ] {
        let _ = parsed(markdown);
    }
}

/// Every task checkbox's offset in `text`, in reading order.
fn task_offsets(text: &str) -> Vec<usize> {
    fn walk(blocks: &[Block], out: &mut Vec<usize>) {
        for block in blocks {
            match block {
                Block::List(list) => {
                    for item in &list.items {
                        out.extend(item.task_offset);
                        walk(&item.blocks, out);
                    }
                }
                Block::Quote(blocks) => walk(blocks, out),
                Block::Alert(alert) => walk(&alert.blocks, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&parse(text).blocks, &mut out);
    out
}

#[test]
fn task_offsets_point_between_the_brackets_of_each_checkbox() {
    let text = "Intro ü\r\n\n- [ ] one\n- [x] two\n  - [X] nested\n> - [ ] quoted\n1. [ ] numbered\n- plain [ ] item\n";
    let offsets = task_offsets(text);
    let marks: Vec<&str> = offsets.iter().map(|&at| &text[at..=at]).collect();
    assert_eq!(marks, [" ", "x", "X", " ", " "]);
    for &at in &offsets {
        assert_eq!(&text[at - 1..at], "[");
        assert_eq!(&text[at + 1..at + 2], "]");
    }
}

#[test]
fn toggling_a_task_changes_exactly_one_character() {
    let text = "- [ ] write tests\n- [x] write code\n";
    let offsets = task_offsets(text);
    let ticked = toggle_task(text, offsets[0]).unwrap();
    assert_eq!(ticked, "- [x] write tests\n- [x] write code\n");
    let unticked = toggle_task(text, offsets[1]).unwrap();
    assert_eq!(unticked, "- [ ] write tests\n- [ ] write code\n");
    let changed = text
        .bytes()
        .zip(ticked.bytes())
        .filter(|(before, after)| before != after)
        .count();
    assert_eq!((changed, ticked.len()), (1, text.len()));
}

#[test]
fn a_stale_offset_toggles_nothing() {
    let text = "- [ ] write tests\n";
    assert_eq!(toggle_task(text, 0), None, "not inside brackets");
    assert_eq!(toggle_task(text, 2), None, "the bracket itself");
    assert_eq!(toggle_task(text, 400), None, "past the end");
    assert_eq!(toggle_task("[ü]", 1), None, "not one ASCII character");
    assert_eq!(
        toggle_task("see [a link](x)", 5),
        None,
        "a bracket that does not close right after"
    );
}
