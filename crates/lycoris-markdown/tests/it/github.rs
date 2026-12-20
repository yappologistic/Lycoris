//! GitHub's rendering rules beyond `CommonMark`, each checked against `POST /markdown` or the
//! HTML GitHub's API returns: where math starts, the HTML it allows, emoji, references and
//! commit hashes, titles and commit messages.

use expect_test::{Expect, expect};
use lycoris_markdown::html::{Token, decode_entities, tokenize};
use lycoris_markdown::{parse_commit_message, parse_title};

use crate::support::{inlines, parsed};

fn check(markdown: &str, expected: &Expect) {
    expected.assert_eq(&parsed(markdown));
}

/// An opening `$` counts only at the start of a text, after whitespace or after `(`; a
/// closing one not before a letter, digit or `_`.
#[test]
fn math_starts_only_where_github_starts_it() {
    check(
        "x$y$ z, -$y$ z, [$y$ z, ($y$) z\n\n\
         **b**$y$ z and $y$_ z and $a$b$c$ d\n\n\
         $a $b$ and $a$$b$ and $5 and $10",
        &expect![[r#"
            p: "x$y$ z, -$y$ z, [$y$ z, (" math("y") ") z"
            p: strong["b"] math("y") " z and $y$_ z and $a$b$c$ d"
            p: "$a " math("b") " and " math("a") "$b$ and $5 and $10"
        "#]],
    );
}

/// GitHub finds no math under emphasis or a raw `<b>`, at any depth; strong emphasis,
/// strikethrough and the other tags hold math.
#[test]
fn emphasis_holds_no_math() {
    check(
        "_$y$_ and *$y$* and _a $y$_ and <em>$y$</em> and <b>$y$</b>\n\n\
         **_$y$_** and ***$y$*** and <em><span>$y$</span></em> and _@octo #1_\n\n\
         **$y$** and ~~$y$~~ and <i>$y$</i> and <strong>$y$</strong> and *a*$y$",
        &expect![[r#"
            p: em["$y$"] " and " em["$y$"] " and " em["a $y$"] " and " em["$y$"] " and " strong["$y$"]
            p: strong[em["$y$"]] " and " em[strong["$y$"]] " and " em["$y$"] " and " em[@octo " " #1]
            p: strong[math("y")] " and " del[math("y")] " and " em[math("y")] " and " strong[math("y")] " and " em["a"] math("y")
        "#]],
    );
}

/// A tight list item has no paragraph element, so `$$…$$` there is inline math; a quote's
/// paragraph is a paragraph.
#[test]
fn display_math_needs_a_paragraph() {
    check(
        "- $$a$$\n- b\n\n> $$c$$",
        &expect![[r#"
            list bullet tight:
              -
                p: displaymath("a")
              -
                p: "b"
            quote:
              math: "c"
        "#]],
    );
}

/// The HTML GitHub keeps is structure; the rest is unwrapped or shown as text.
#[test]
fn allowed_html_is_structure_and_the_rest_is_text() {
    check(
        "<details open><summary>More <b>here</b></summary>\n\n- inside\n\n</details>\n\n\
         <p align=\"center\">mid</p>\n\n\
         a <kbd>Ctrl</kbd> <sup>2</sup> <ins>i</ins> <mark>m</mark> <u>u</u> \
         <script>x</script> &copy;",
        &expect![[r#"
            details open: "More " strong["here"]
              list bullet tight:
                -
                  p: "inside"
            aligned Center:
              p: "mid"
            p: "a " kbd["Ctrl"] " " sup["2"] " " ins["i"] " " mark["m"] " u <script>x</script> ©"
        "#]],
    );
}

/// As in GitHub's HTML: a block tag ends an open paragraph but stays inside a heading
/// (bots wrap `<details>` in `<h6>` to show it small and muted) until `</h6>`, and an
/// aligned `<div>` holds blocks until its own `</div>`.
#[test]
fn block_tags_end_paragraphs_and_stay_inside_headings_and_divs() {
    check(
        "<h6>\n<details>\n<summary>Walkthrough</summary>\n\ninside\n\n</details>\n</h6>\n\n\
         after\n\n<p>text <div align=\"center\">\n\n## Title\n\nbody\n\n</div>\n\nend",
        &expect![[r#"
            h6 holding:
              details: "Walkthrough"
                p: "inside"
            p: "after"
            p: "text"
            aligned Center:
              h2: "Title"
              p: "body"
            p: "end"
        "#]],
    );
}

/// GitHub parses its rendered HTML, so a block tag partway through a paragraph ends it and
/// the rest of the paragraph's text stands outside it; tags nested in emphasis are left
/// alone. In a tight list item the heading stays inside the item.
#[test]
fn block_tags_inside_a_paragraph_end_it() {
    check(
        "a <center>c</center> d\n\n\
         a <div align=\"center\">b</div> c\n\n\
         x <h1>t</h1> y\n\n\
         a <span>b <p>c</p> d</span> e\n\n\
         a **b <div>c</div> d** e\n\n\
         > a <ul><li>x</li></ul> c\n\n\
         1. a <h2>t</h2> b\n\n\
         x <h3>open\n\nnext",
        &expect![[r#"
            p: "a"
            p: "c d"
            p: "a"
            aligned Center:
              p: "b"
            p: "c"
            p: "x"
            h1: "t"
            p: "y"
            p: "a b"
            p: "c"
            p: "d e"
            p: "a " strong["b c d"] " e"
            quote:
              p: "a"
              list bullet tight:
                -
                  p: "x"
              p: "c"
            list ordered from 1 tight:
              -
                p: "a"
                h2: "t"
                p: "b"
            p: "x"
            h3: "open" hard "next"
        "#]],
    );
}

/// GitHub decides by a text's first `:name:` shape: at the start or after whitespace, every
/// known shortcode in that text becomes an emoji; otherwise none does. Probed against
/// `POST /markdown`.
#[test]
fn emoji_shortcodes_become_emoji_and_unknown_ones_stay() {
    check(
        ":tada: :+1: :octocat: :not_an_emoji:\n\n\
         :tada: (:tada:) :tada:x :tada::tada:\n\n\
         std::thread::spawn :tada:\n\n\
         (:tada:) :rocket: and **(:tada:)** :tada:\n\n\
         a: b :tada: and 10:30 :tada:",
        &expect![[r#"
            p: "🎉 👍 :octocat: :not_an_emoji:"
            p: "🎉 (🎉) 🎉x 🎉🎉"
            p: "std::thread::spawn :tada:"
            p: "(:tada:) :rocket: and " strong["(:tada:)"] " 🎉"
            p: "a: b 🎉 and 10:30 🎉"
        "#]],
    );
}

/// Two `$` each followed by `{` are template placeholders (`${{ matrix.shard }}` in a CI
/// job name), not math.
#[test]
fn template_placeholders_are_not_math() {
    check(
        "Tests ${{ matrix.shard }}/${{ inputs.shards }}: and ${a}/${b} but ${a}/$ b and $x/${n}",
        &expect![[r#"
            p: "Tests ${{ matrix.shard }}/${{ inputs.shards }}: and ${a}/${b} but " math("{a}/") " b and " math("x/") "{n}"
        "#]],
    );
}

/// GitHub's sanitizer keeps links to `http`, `https` and `mailto` URLs and to relative
/// ones; any other scheme shows the link's text.
#[test]
fn links_to_other_schemes_show_their_text() {
    check(
        "[file](file:///crates/x.rs) [ftp](ftp://example.com) [js](javascript:alert(1)) \
         [mail](mailto:a@example.com) [rel](docs/a.md) [top](#top) <file:///x> \
         <a href=\"file:///y\">html</a> [colon](a:b/c) [path](a/b:c)",
        &expect![[r#"
            p: "file ftp js " link(other mailto:a@example.com)["mail"] " " link(other docs/a.md)["rel"] " " link(other #top)["top"] " file:///x html colon " link(other a/b:c)["path"]
        "#]],
    );
}

/// A hash joined to a word by `-` is part of the word (`ed25519-dalek`).
#[test]
fn hashes_inside_hyphenated_words_are_text() {
    check(
        "ed25519-dalek and abc1234 and abc1234-dirty",
        &expect![[r#"
            p: "ed25519-dalek and " commit(abc1234) " and abc1234-dirty"
        "#]],
    );
}

#[test]
fn the_tokenizer_decodes_references_next_to_multibyte_text() {
    // A fixed 34-byte window used to end inside the box-drawing characters and leave
    // `&lt;` undecoded.
    let text = "&lt;/location&gt;\n&lt;excerpt&gt;\u{e200}cite\u{e202}turn │ &amp; │";
    assert_eq!(
        decode_entities(text),
        "</location>\n<excerpt>\u{e200}cite\u{e202}turn │ & │"
    );
    let tokens = tokenize("<b class=\"x\">a &amp; b</b><!-- gone -->c");
    let shown: Vec<String> = tokens
        .iter()
        .map(|token| match token {
            Token::Text(text) => format!("text {text}"),
            Token::Start(tag) => format!("start {} {:?}", tag.name, tag.attribute("class")),
            Token::End(name) => format!("end {name}"),
        })
        .collect();
    assert_eq!(
        shown,
        ["start b Some(\"x\")", "text a & b", "end b", "text c"]
    );
}

/// Titles show code spans and nothing else.
#[test]
fn titles_show_only_code_spans() {
    let shown = |title| inlines(&parse_title(title));
    assert_eq!(
        shown("Issue #253: `comment_add` anchors *icons*"),
        r#""Issue #253: " code("comment_add") " anchors *icons*""#
    );
    assert_eq!(shown("a ``b ` c`` d"), r#""a " code("b ` c") " d""#);
    assert_eq!(shown("unclosed ` tick"), r#""unclosed ` tick""#);
}

/// Commit messages are plain text with links: backticks and HTML stay as typed.
#[test]
fn commit_messages_are_plain_text_with_links() {
    let shown = inlines(&parse_commit_message(
        "Fix `x` <b>now</b> (#57)\n\nSee https://example.com/a_(b). Cherry picked from \
         abc1234, thanks @octo\n",
    ));
    assert_eq!(
        shown,
        r#""Fix `x` <b>now</b> (" #57 ")" hard hard "See " link(web https://example.com/a_(b))["https://example.com/a_(b)"] ". Cherry picked from " commit(abc1234) ", thanks " @octo"#
    );
}

/// A `<picture>` offers an image per colour scheme (how review bots publish icons for dark
/// and light pages): the `<img>` inside keeps them, the first candidate of each `srcset`, and a
/// `<source>` outside a picture or for another media query is ignored.
#[test]
fn picture_sources_for_each_colour_scheme_stay_with_their_image() {
    check(
        "<picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"https://a.example/d.svg 1x, https://a.example/d2.svg 2x\"><source media=\"(prefers-color-scheme: light)\" srcset=\"https://a.example/l.svg\"><img src=\"https://a.example/f.png\" alt=\"Medium\" height=\"18\"></picture>\n\n\
         <picture><source media=\"(min-width: 600px)\" srcset=\"https://a.example/w.png\"><img src=\"https://a.example/n.png\" alt=\"n\"></picture> <img src=\"https://a.example/after.png\" alt=\"after\"><source media=\"(prefers-color-scheme: dark)\" srcset=\"https://a.example/x.png\">",
        &expect![[r#"
            p: image(web https://a.example/f.png, "Medium" NonexSome(18) dark=web https://a.example/d.svg light=web https://a.example/l.svg)
            p: image(web https://a.example/n.png, "n") " " image(web https://a.example/after.png, "after")
        "#]],
    );
}

/// `width` and `height` are read as a browser reads what GitHub's sanitizer keeps: a unit or
/// junk after the digits is ignored, a fraction is dropped, `%` makes the width a share of
/// the column (capped at all of it) and a percentage height draws at the image's own
/// proportions; zero or no digits is no size.
#[test]
fn image_sizes_are_read_as_a_browser_reads_them() {
    check(
        "<img src=\"https://a.example/a.png\" width=\" 230px\" height=\"143.75\">\n\
         <img src=\"https://a.example/b.png\" width=\"50%\" height=\"40%\">\n\
         <img src=\"https://a.example/c.png\" width=\"250%\">\n\
         <img src=\"https://a.example/d.png\" width=\"0\" height=\"auto\">\n\
         <img src=\"https://a.example/e.png\" width=\"12abc\">",
        &expect![[r#"
            p: image(web https://a.example/a.png, "" Some(230)xSome(143)) " " image(web https://a.example/b.png, "" 50%xNone) " " image(web https://a.example/c.png, "" 100%xNone) " " image(web https://a.example/d.png, "") " " image(web https://a.example/e.png, "" Some(12)xNone)
        "#]],
    );
}
