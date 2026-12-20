//! Expected parses of real git output (the corpus in `tests/fixtures/`) and of hand-written
//! inputs git never produces but other sources do (bare GitHub hunks, traditional diffs,
//! damaged text).
//!
//! Each expectation was checked by hand against the input. `UPDATE_EXPECT=1` rewrites them;
//! review such updates line by line.

use expect_test::{Expect, expect};

use crate::support::render;

#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "the expect-test idiom: each call site writes its `expect![[...]]` inline"
)]
fn check(input: &[u8], expect: Expect) {
    expect.assert_eq(&render(&lycoris_diff::parse(input)));
}

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!("../fixtures/", $name, ".diff"))
    };
}

#[test]
fn binary() {
    check(
        fixture!("binary"),
        expect![[r#"
        Modified "img.png" -> "img.png"
          mode 100644 -> 100644
          binary None -> None
    "#]],
    );
}

#[test]
fn binary_patch_delta() {
    check(
        fixture!("binary_patch_delta"),
        expect![[r#"
        Modified "big.bin" -> "big.bin"
          mode 100644 -> 100644
          binary None -> None
    "#]],
    );
}

#[test]
fn binary_patch_literal() {
    check(
        fixture!("binary_patch_literal"),
        expect![[r#"
        Added - -> "blob.bin"
          mode - -> 100644
          binary None -> Some(4)
    "#]],
    );
}

#[test]
fn combined() {
    check(
        fixture!("combined"),
        expect![[r#"
        Modified "m" -> "m"
          unparsed "diff --cc m\nindex 4963b44,b1c72b4..bb976d0\n--- a/m\n+++ b/m\n@@@ -1,3 -1,3 +1,3 @@@\n  base\n- main\n -side\n++resolved\n  end\n"
    "#]],
    );
}

#[test]
fn combined_binary() {
    check(
        fixture!("combined_binary"),
        expect![[r#"
        Modified "image.bin" -> "image.bin"
          binary None -> None
    "#]],
    );
}

#[test]
fn copy() {
    check(
        fixture!("copy"),
        expect![[r#"
        Copied "src.txt" -> "dst.txt"
          mode 100644 -> 100644
          similarity 92%
          @@ -1,6 +1,6 @@ ""
              1   1  "copy 1"
              2   2  "copy 2"
              3     -"copy 3"
                  3 +"copy three"
              4   4  "copy 4"
              5   5  "copy 5"
              6   6  "copy 6"
    "#]],
    );
}

#[test]
fn crlf() {
    check(
        fixture!("crlf"),
        expect![[r#"
        Modified "f" -> "f"
          mode 100644 -> 100644
          @@ -1,3 +1,4 @@ ""
              1   1  "one\r"
              2     -"two\r"
                  2 +"TWO\r"
              3   3  "three\r"
                  4 +"four\r"
    "#]],
    );
}

#[test]
fn dash_lines() {
    check(
        fixture!("dash_lines"),
        expect![[r#"
        Modified "q.sql" -> "q.sql"
          mode 100644 -> 100644
          @@ -1,3 +1,3 @@ ""
              1     -"select 1;"
              2     -"-- a comment"
                  1 +"select 2;"
              3   2  "++counter;"
                  3 +"--- dashes"
    "#]],
    );
}

#[test]
fn deleted_file() {
    check(
        fixture!("deleted_file"),
        expect![[r#"
        Deleted "gone.txt" -> -
          mode 100644 -> -
          @@ -1,2 +0,0 @@ ""
              1     -"first"
              2     -"second"
    "#]],
    );
}

#[test]
fn empty_files() {
    check(
        fixture!("empty_files"),
        expect![[r#"
        Added - -> "empty_new"
          mode - -> 100644
        Deleted "empty_old" -> -
          mode 100644 -> -
    "#]],
    );
}

#[test]
fn eol_crlf_to_lf() {
    check(
        fixture!("eol_crlf_to_lf"),
        expect![[r#"
        Modified "f" -> "f"
          mode 100644 -> 100644
          @@ -1,3 +1,3 @@ ""
              1     -"one\r"
              2     -"two\r"
              3     -"three\r"
                  1 +"one"
                  2 +"two"
                  3 +"three"
    "#]],
    );
}

#[test]
fn format_patch() {
    check(
        fixture!("format_patch"),
        expect![[r#"
        Modified - -> -
          unparsed "From f1b7f3f8438fa48a8932a65b6888c43a224dadf2 Mon Sep 17 00:00:00 2001\nFrom: Test <test@example.com>\nDate: Thu, 1 Jan 2026 00:00:00 +0000\nSubject: [PATCH] second\n\n---\n p.txt | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)\n\n"
        Modified "p.txt" -> "p.txt"
          mode 100644 -> 100644
          @@ -1,1 +1,1 @@ ""
              1     -"a"
                  1 +"b"
        Modified - -> -
          unparsed "-- \n2.56.1\n\n"
    "#]],
    );
}

#[test]
fn mode_and_content() {
    check(
        fixture!("mode_and_content"),
        expect![[r##"
        Modified "run.sh" -> "run.sh"
          mode 100644 -> 100755
          @@ -1,1 +1,2 @@ ""
              1   1  "#!/bin/sh"
                  2 +"echo hi"
    "##]],
    );
}

#[test]
fn mode_change() {
    check(
        fixture!("mode_change"),
        expect![[r#"
        Modified "run.sh" -> "run.sh"
          mode 100644 -> 100755
    "#]],
    );
}

#[test]
fn multi_hunk() {
    check(
        fixture!("multi_hunk"),
        expect![[r#"
        Modified "f.txt" -> "f.txt"
          mode 100644 -> 100644
          @@ -1,5 +1,5 @@ ""
              1   1  "line 1"
              2     -"line 2"
                  2 +"line two"
              3   3  "line 3"
              4   4  "line 4"
              5   5  "line 5"
          @@ -25,6 +25,6 @@ "line 24"
             25  25  "line 25"
             26  26  "line 26"
             27  27  "line 27"
             28     -"line 28"
                 28 +"line twenty-eight"
             29  29  "line 29"
             30  30  "line 30"
        Modified "s.rs" -> "s.rs"
          mode 100644 -> 100644
          @@ -4,7 +4,7 @@ "fn alpha() {"
              4   4  "    a3"
              5   5  "    a4"
              6   6  "    a5"
              7     -"    a6"
                  7 +"    a6 changed"
              8   8  "    a7"
              9   9  "    a8"
             10  10  "    a9"
          @@ -21,7 +21,8 @@ "fn beta() {"
             21  21  "    b6"
             22  22  "    b7"
             23  23  "    b8"
             24     -"    b9"
                 24 +"    b9 changed"
                 25 +"    b9b"
             25  26  "    b10"
             26  27  "    b11"
             27  28  "    b12"
    "#]],
    );
}

#[test]
fn new_file() {
    check(
        fixture!("new_file"),
        expect![[r#"
        Added - -> "added.txt"
          mode - -> 100644
          @@ -0,0 +1,2 @@ ""
                  1 +"first"
                  2 +"second"
    "#]],
    );
}

#[test]
fn no_index() {
    check(
        fixture!("no_index"),
        expect![[r#"
        Modified "left" -> "right"
          mode 100644 -> 100644
          @@ -1,2 +1,2 @@ ""
              1   1  "alpha"
              2     -"beta"
                  2 +"gamma"
    "#]],
    );
}

#[test]
fn no_newline_added() {
    check(
        fixture!("no_newline_added"),
        expect![[r#"
        Modified "f" -> "f"
          mode 100644 -> 100644
          @@ -1,2 +1,2 @@ ""
              1   1  "a"
              2     -"b" ⏎̸
                  2 +"b"
    "#]],
    );
}

#[test]
fn no_newline_append() {
    check(
        fixture!("no_newline_append"),
        expect![[r#"
        Modified "f" -> "f"
          mode 100644 -> 100644
          @@ -1,2 +1,4 @@ ""
              1   1  "a"
              2     -"b" ⏎̸
                  2 +"b"
                  3 +"c"
                  4 +"d"
    "#]],
    );
}

#[test]
fn no_newline_both() {
    check(
        fixture!("no_newline_both"),
        expect![[r#"
        Modified "f" -> "f"
          mode 100644 -> 100644
          @@ -1,2 +1,2 @@ ""
              1   1  "a"
              2     -"b" ⏎̸
                  2 +"c" ⏎̸
    "#]],
    );
}

#[test]
fn no_newline_removed() {
    check(
        fixture!("no_newline_removed"),
        expect![[r#"
        Modified "f" -> "f"
          mode 100644 -> 100644
          @@ -1,2 +1,2 @@ ""
              1   1  "a"
              2     -"b"
                  2 +"b" ⏎̸
    "#]],
    );
}

#[test]
fn non_utf8() {
    check(
        fixture!("non_utf8"),
        expect![[r#"
        Modified "café.txt" -> "café.txt"
          mode 100644 -> 100644
          @@ -1,1 +1,1 @@ ""
              1     -"x"
                  1 +"y"
        Modified "lat\xe9.txt" -> "lat\xe9.txt"
          mode 100644 -> 100644
          @@ -1,1 +1,1 @@ ""
              1     -"a"
                  1 +"b\xe9"
        Modified "tab\tname.txt" -> "tab\tname.txt"
          mode 100644 -> 100644
          @@ -1,1 +1,1 @@ ""
              1     -"q"
                  1 +"r"
    "#]],
    );
}

#[test]
fn rename_pure() {
    check(
        fixture!("rename_pure"),
        expect![[r#"
        Renamed "a.txt" -> "b.txt"
          similarity 100%
    "#]],
    );
}

#[test]
fn rename_with_edit() {
    check(
        fixture!("rename_with_edit"),
        expect![[r#"
        Renamed "old.txt" -> "new.txt"
          mode 100644 -> 100644
          similarity 93%
          @@ -7,7 +7,7 @@ "row 6"
              7   7  "row 7"
              8   8  "row 8"
              9   9  "row 9"
             10     -"row 10"
                 10 +"row ten"
             11  11  "row 11"
             12  12  "row 12"
             13  13  "row 13"
    "#]],
    );
}

#[test]
fn spaces() {
    check(
        fixture!("spaces"),
        expect![[r#"
        Modified "edit me.txt" -> "edit me.txt"
          mode 100644 -> 100644
          @@ -1,1 +1,1 @@ ""
              1     -"one"
                  1 +"two"
        Renamed "with space.txt" -> "still spaced.txt"
          similarity 100%
    "#]],
    );
}

#[test]
fn submodule() {
    check(
        fixture!("submodule"),
        expect![[r#"
        Modified "sub" -> "sub"
          mode 160000 -> 160000
          @@ -1,1 +1,1 @@ ""
              1     -"Subproject commit 7cb9704256c881e257928d4883dfb68a28fc3028"
                  1 +"Subproject commit 266e291d618fad43b61581ca003af2d38efac5a1"
    "#]],
    );
}

#[test]
fn symlink_and_type_change() {
    check(
        fixture!("symlink_and_type_change"),
        expect![[r#"
        Deleted "file" -> -
          mode 100644 -> -
          @@ -1,1 +0,0 @@ ""
              1     -"f"
        Added - -> "file"
          mode - -> 120000
          @@ -0,0 +1,1 @@ ""
                  1 +"link" ⏎̸
        Modified "link" -> "link"
          mode 120000 -> 120000
          @@ -1,1 +1,1 @@ ""
              1     -"target-one" ⏎̸
                  1 +"target-two" ⏎̸
    "#]],
    );
}

#[test]
fn bare_hunks_from_github() {
    check(
        b"@@ -1,2 +1,2 @@ fn main() {\n-    old();\n+    new();\n }\n@@ -10 +10,2 @@\n x\n+y\n",
        expect![[r#"
        Modified - -> -
          @@ -1,2 +1,2 @@ "fn main() {"
              1     -"    old();"
                  1 +"    new();"
              2   2  "}"
          @@ -10,1 +10,2 @@ ""
             10  10  "x"
                 11 +"y"
    "#]],
    );
}

#[test]
fn traditional_unified_diff() {
    check(b"--- old.txt\t2026-01-01 00:00:00.000000000 +0000\n+++ new.txt\t2026-01-02 00:00:00.000000000 +0000\n@@ -1 +1 @@\n-a\n+b\n", expect![[r#"
        Modified "old.txt" -> "new.txt"
          @@ -1,1 +1,1 @@ ""
              1     -"a"
                  1 +"b"
    "#]]);
}

#[test]
fn blank_context_without_space() {
    check(
        b"@@ -1,3 +1,3 @@\n a\n\n-b\n+c\n",
        expect![[r#"
        Modified - -> -
          @@ -1,3 +1,3 @@ ""
              1   1  "a"
              2   2  ""
              3     -"b"
                  3 +"c"
    "#]],
    );
}

#[test]
fn truncated_hunk_keeps_its_lines() {
    check(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,5 +1,5 @@\n a\n-b\n+c\ndiff --git a/g b/g\n--- a/g\n+++ b/g\n@@ -1 +1 @@\n-x\n+y\n", expect![[r#"
        Modified "f" -> "f"
          @@ -1,5 +1,5 @@ ""
              1   1  "a"
              2     -"b"
                  2 +"c"
        Modified "g" -> "g"
          @@ -1,1 +1,1 @@ ""
              1     -"x"
                  1 +"y"
    "#]]);
}

#[test]
fn malformed_hunk_header_keeps_section_raw() {
    check(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,x +1 @@\n-a\n+b\ndiff --git a/g b/g\nnew file mode 100644\n", expect![[r#"
        Modified "f" -> "f"
          unparsed "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,x +1 @@\n-a\n+b\n"
        Added - -> "g"
          mode - -> 100644
    "#]]);
}

#[test]
fn minus_line_without_plus_keeps_section_raw() {
    check(
        b"diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n",
        expect![[r#"
        Modified "f" -> "f"
          unparsed "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n"
    "#]],
    );
}

#[test]
fn stray_text_between_files() {
    check(b"commit 1234\nAuthor: someone\n\n    message\n\ndiff --git a/f b/f\nnew file mode 100644\n", expect![[r#"
        Modified - -> -
          unparsed "commit 1234\nAuthor: someone\n\n    message\n\n"
        Added - -> "f"
          mode - -> 100644
    "#]]);
}

#[test]
fn empty_input() {
    check(b"", expect![[r""]]);
}

#[test]
fn text_without_trailing_newline() {
    check(
        b"@@ -1 +1 @@\n-a\n+b",
        expect![[r#"
        Modified - -> -
          @@ -1,1 +1,1 @@ ""
              1     -"a"
                  1 +"b"
    "#]],
    );
}
