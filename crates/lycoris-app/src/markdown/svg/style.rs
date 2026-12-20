//! Style sheets (`<style>` elements) of an untrusted SVG, rewritten into a plain form whose
//! cost is known before `usvg` applies them.
//!
//! `usvg` applies every rule of every style sheet to every element, and its selector
//! matching backtracks over all ancestors for each descendant combinator with no memo: a
//! rule that never matches costs about `depth^combinators` per element (`nomatch * * * * * *
//! *` over 60 nested groups took 39 s in one parse, ten combinators would take days, and a
//! parse cannot be interrupted). So `usvg` never sees an author's style sheet: [`sheet`]
//! keeps only what it understands and writes it back out in a form with one meaning,
//!
//! - rules `selector, selector { name: value; ... }`, at-rules (`@media`, `@import`,
//!   `@keyframes`) and anything nested dropped;
//! - selectors made of type, `*`, `.class`, `#id` and `:first-child` parts joined by
//!   descendant (space), child (`>`) or adjacent (`+`) combinators, anything else (attribute
//!   selectors, other pseudo-classes, escapes, non-ASCII names) dropped with its selector:
//!   `usvg` never matches those anyway;
//! - declarations whose value has no braces, backslashes or unbalanced quotes, minus the
//!   ones that reference other elements' content (`mask`, `clip-path`, `filter`, markers,
//!   and `url(…)` anywhere but `fill` and `stroke`): references are counted from the
//!   document's attributes before `usvg` builds anything (see `links`), and a rule's
//!   elements are not known without matching it.
//!
//! What it keeps has a cost per element, [`Sheet::work_per_element`]; a selector with more
//! than [`MAX_DESCENDANT_COMBINATORS`] descendant combinators refuses the whole image
//! (badges and icons use none). Since the output is the sheet's own plain form, rewriting it
//! again changes nothing.
//!
//! # Threading
//!
//! Pure functions; run on the background executor with the rest of the SVG checks.

/// The most descendant combinators in one selector: each one multiplies the matching work
/// per element by the depth of the document.
const MAX_DESCENDANT_COMBINATORS: u32 = 2;

/// Declarations that make an element use another element's content: kept out of style
/// sheets, because the elements a rule applies to are not known before matching it.
const REFERENCING_PROPERTIES: &[&str] = &[
    "mask",
    "clip-path",
    "filter",
    "marker",
    "marker-start",
    "marker-mid",
    "marker-end",
];

/// A style sheet in its plain form.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Sheet {
    /// The rules kept, written back out.
    pub(super) text: String,
    /// An upper bound on the selector matching steps and declarations applied for one
    /// element, given the document's depth.
    pub(super) work_per_element: u64,
    /// The ids `fill: url(#id)` and `stroke: url(#id)` declarations point at.
    pub(super) paint_links: Vec<String>,
}

/// The plain form of the style sheet `css` in a document `depth` elements deep, or `None`
/// when a selector is too costly to match (module docs).
pub(super) fn sheet(css: &str, depth: u64) -> Option<Sheet> {
    let css = without_comments(css);
    let mut sheet = Sheet::default();
    let mut rest = css.as_str();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(at_rule) = rest.strip_prefix('@') {
            rest = after_at_rule(at_rule);
            continue;
        }
        let Some(open) = rest.find(['{', '}']) else {
            break;
        };
        let (prelude, block) = rest.split_at(open);
        let Some(inside) = block.strip_prefix('{') else {
            // A stray `}`.
            rest = block.strip_prefix('}').unwrap_or_default();
            continue;
        };
        let body = match inside.find(['{', '}']) {
            Some(close) if inside[close..].starts_with('}') => {
                rest = &inside[close + 1..];
                &inside[..close]
            }
            // A block inside the rule's block: not a plain rule.
            Some(_) => {
                rest = after_block(block);
                continue;
            }
            None => {
                rest = "";
                inside
            }
        };
        sheet.rule(prelude, body, depth)?;
    }
    Some(sheet)
}

impl Sheet {
    /// Adds the rule `prelude { body }` when anything of it is kept.
    fn rule(&mut self, prelude: &str, body: &str, depth: u64) -> Option<()> {
        let mut declarations = String::new();
        let mut count = 0_u64;
        let mut paint_links = Vec::new();
        for declaration in body.split(';') {
            let Some((name, value)) = declaration.split_once(':') else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            if !is_ident(name) || value.is_empty() || !plain_value(value) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if REFERENCING_PROPERTIES.contains(&lower.as_str()) {
                continue;
            }
            if value.contains("url(") {
                if !matches!(lower.as_str(), "fill" | "stroke") {
                    continue;
                }
                paint_links.extend(super::links::url_ids(value).map(str::to_owned));
            }
            declarations.push_str(name);
            declarations.push(':');
            declarations.push_str(value);
            declarations.push(';');
            count += 1;
        }
        if count == 0 {
            return Some(());
        }
        let mut selectors = Vec::new();
        for selector in prelude.split(',') {
            let Some(selector) = Selector::parse(selector) else {
                continue;
            };
            if selector.descendants > MAX_DESCENDANT_COMBINATORS {
                tracing::debug!(
                    combinators = selector.descendants,
                    "an SVG style sheet has a selector too costly to match"
                );
                return None;
            }
            let matching = depth
                .max(1)
                .saturating_pow(selector.descendants)
                .saturating_mul(selector.components);
            self.work_per_element = self
                .work_per_element
                .saturating_add(matching)
                .saturating_add(count);
            selectors.push(selector.text);
        }
        if selectors.is_empty() {
            return Some(());
        }
        self.text.push_str(&selectors.join(","));
        self.text.push('{');
        self.text.push_str(&declarations);
        self.text.push('}');
        self.paint_links.extend(paint_links);
        Some(())
    }
}

/// A selector in its plain form.
struct Selector {
    text: String,
    /// Its compound selectors.
    components: u64,
    /// The descendant combinators between them.
    descendants: u32,
}

impl Selector {
    /// `text` as a plain selector, or `None` when it has a part `usvg` cannot match or the
    /// plain form leaves out.
    fn parse(text: &str) -> Option<Selector> {
        let bytes = text.trim().as_bytes();
        if bytes.is_empty() {
            return None;
        }
        let mut out = String::new();
        let mut components = 0_u64;
        let mut descendants = 0_u32;
        let mut at = 0;
        loop {
            let start = at;
            at = compound(bytes, at)?;
            out.push_str(std::str::from_utf8(bytes.get(start..at)?).ok()?);
            components += 1;
            if at == bytes.len() {
                break;
            }
            let mut spaced = false;
            while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
                spaced = true;
            }
            match bytes.get(at) {
                Some(&combinator @ (b'>' | b'+')) => {
                    out.push(char::from(combinator));
                    at += 1;
                    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                        at += 1;
                    }
                }
                Some(_) if spaced => {
                    out.push(' ');
                    descendants += 1;
                }
                _ => return None,
            }
        }
        Some(Selector {
            text: out,
            components,
            descendants,
        })
    }
}

/// The end of the compound selector starting at `at`: an optional type or `*`, then any
/// `.class`, `#id` and `:first-child` parts, at least one part in all.
fn compound(bytes: &[u8], mut at: usize) -> Option<usize> {
    let start = at;
    if bytes.get(at) == Some(&b'*') {
        at += 1;
    } else if let Some(end) = ident_end(bytes, at) {
        at = end;
    }
    loop {
        match bytes.get(at) {
            Some(b'.' | b'#') => at = ident_end(bytes, at + 1)?,
            Some(b':') => {
                let end = ident_end(bytes, at + 1)?;
                if bytes.get(at + 1..end) != Some(b"first-child".as_slice()) {
                    return None;
                }
                at = end;
            }
            _ => break,
        }
    }
    (at > start).then_some(at)
}

/// The end of the ASCII identifier (`-?[A-Za-z_][A-Za-z0-9_-]*`) starting at `at`.
fn ident_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    if bytes.get(at) == Some(&b'-') {
        at += 1;
    }
    if !bytes
        .get(at)
        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
    {
        return None;
    }
    at += 1;
    while bytes
        .get(at)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        at += 1;
    }
    Some(at)
}

fn is_ident(text: &str) -> bool {
    ident_end(text.as_bytes(), 0) == Some(text.len())
}

/// Whether a declaration's value can be written back as it is: no braces or backslashes,
/// and every quote closed.
fn plain_value(value: &str) -> bool {
    let mut quote = None;
    for byte in value.bytes() {
        match (quote, byte) {
            (_, b'{' | b'}' | b'\\') => return false,
            (None, b'"' | b'\'') => quote = Some(byte),
            (Some(open), _) if open == byte => quote = None,
            _ => {}
        }
    }
    quote.is_none()
}

/// `css` with each comment replaced by a space; an unclosed comment ends the text.
fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        out.push(' ');
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// What follows an at-rule (its name and prelude starting `text`): after its `;`, or after
/// its block.
fn after_at_rule(text: &str) -> &str {
    match text.find([';', '{']) {
        Some(end) if text[end..].starts_with(';') => &text[end + 1..],
        Some(end) => after_block(&text[end..]),
        None => "",
    }
}

/// What follows the block that `text` starts with (at its `{`), braces counted.
fn after_block(text: &str) -> &str {
    let mut open = 0_usize;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => open += 1,
            b'}' => {
                open = open.saturating_sub(1);
                if open == 0 {
                    return &text[at + 1..];
                }
            }
            _ => {}
        }
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(css: &str) -> String {
        sheet(css, 8).expect("not refused").text
    }

    #[test]
    fn simple_rules_are_kept_in_their_plain_form() {
        assert_eq!(
            plain(".cls-1 { fill: #fff; stroke : none }\n text{font-size:11px}"),
            ".cls-1{fill:#fff;stroke:none;}text{font-size:11px;}"
        );
        assert_eq!(
            plain("g > rect.a, svg  g+path:first-child, #x{fill:red}"),
            "g>rect.a,svg g+path:first-child,#x{fill:red;}"
        );
        assert_eq!(
            plain("text { font: 600 18px 'Segoe UI', Ubuntu, sans-serif }"),
            "text{font:600 18px 'Segoe UI', Ubuntu, sans-serif;}"
        );
    }

    #[test]
    fn the_plain_form_is_its_own_plain_form() {
        let once = plain(
            "/* c */ .a, b c {fill:red; stroke: url( #g ) ; mask:url(#m)} @media x { a{} } d>e{opacity:.5}",
        );
        assert_eq!(plain(&once), once);
        assert_eq!(once, ".a,b c{fill:red;stroke:url( #g );}d>e{opacity:.5;}");
    }

    #[test]
    fn what_usvg_cannot_match_or_could_misread_is_dropped() {
        for css in [
            "@import url(https://example.com/a.css); @font-face { src: url(x) }",
            "@media screen { rect { fill: red } }",
            "a[href] { fill: red }",
            "a:hover { fill: red }",
            "a ~ b { fill: red }",
            "\\61 { fill: red }",
            "é { fill: red }",
            "a { b { fill: red } }",
            "a { content: \"}\" }",
            "a { fill: red\\; }",
            "a { font-family: 'open }",
            "a { mask: url(#m); clip-path: url(#c); filter: url(#f); marker-end: url(#k) }",
            "a { background: url(#g) }",
            "> a { fill: red }",
            "a > { fill: red }",
        ] {
            assert_eq!(plain(css), "", "{css}");
        }
        // A quote in a selector (where `usvg`'s parser reads a string that may hold a
        // brace) never reaches the output, and neither does anything after the brace it
        // would have hidden.
        assert_eq!(plain(r#"[a="{"] * * * * {fill:red} b{fill:blue}"#), "");
    }

    #[test]
    fn costly_selectors_refuse_the_image() {
        assert!(sheet("nomatch * * * * { fill: red }", 60).is_none());
        assert!(sheet("a b c { fill: red }", 60).is_some());
        let sheet = sheet("a b c { fill: red; stroke: blue }", 10).unwrap();
        // 10² ancestor walks for 3 components, plus the two declarations.
        assert_eq!(sheet.work_per_element, 100 * 3 + 2);
    }

    #[test]
    fn paint_links_are_reported() {
        let sheet = sheet(".a{fill:url(#one)} .b{stroke:url('#two')}", 4).unwrap();
        assert_eq!(sheet.paint_links, ["one", "two"]);
    }
}
