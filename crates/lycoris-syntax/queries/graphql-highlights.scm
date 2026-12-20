; GraphQL highlights for tree-sitter-graphql 0.2.1 (MIT), written for this crate: the grammar
; ships no queries. Captures use the names the other bundled queries use, so the colours match
; theirs: type names as types, fields and arguments as properties, operation and fragment
; names as functions, directives as attributes, enum values as constants.

(comment) @comment

(string_value) @string
(description (string_value) @comment)

[(int_value) (float_value)] @number
(boolean_value) @boolean
(null_value) @constant.builtin
(enum_value) @constant
(directive_location) @constant

(named_type (name) @type)
([
  (object_type_definition)
  (interface_type_definition)
  (union_type_definition)
  (enum_type_definition)
  (input_object_type_definition)
  (scalar_type_definition)
  (object_type_extension)
  (interface_type_extension)
  (union_type_extension)
  (enum_type_extension)
  (input_object_type_extension)
  (scalar_type_extension)
] (name) @type)

(field (name) @property)
(alias (name) @property)
(field_definition (name) @property)
(input_value_definition (name) @property)
(argument (name) @property)
(object_field (name) @property)

(operation_definition (name) @function)
(fragment_name (name) @function)

(directive "@" @attribute (name) @attribute)
(directive_definition "@" @attribute (name) @attribute)

(variable) @variable

[
  "query"
  "mutation"
  "subscription"
  "fragment"
  "on"
  "type"
  "interface"
  "union"
  "enum"
  "input"
  "scalar"
  "schema"
  "extend"
  "implements"
  "directive"
  "repeatable"
] @keyword

["{" "}" "(" ")" "[" "]"] @punctuation.bracket
[":" "=" "|" "&" "!" "..." "$"] @punctuation.delimiter
