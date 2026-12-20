; Markdown block injections, from tree-sitter-md 0.5.4 (MIT), with one change: the inline
; grammar's injection includes the `inline` node's children. Without it tree-sitter-highlight
; subtracts the node's hidden children from the range and the inline grammar sees nothing.
(fenced_code_block
  (info_string
    (language) @injection.language)
  (code_fence_content) @injection.content)

((html_block) @injection.content
  (#set! injection.language "html"))

(document
  .
  (section
    .
    (thematic_break)
    (_) @injection.content
    (thematic_break))
  (#set! injection.language "yaml"))

((minus_metadata) @injection.content
  (#set! injection.language "yaml"))

((plus_metadata) @injection.content
  (#set! injection.language "toml"))

((inline) @injection.content
  (#set! injection.include-children)
  (#set! injection.language "markdown_inline"))
