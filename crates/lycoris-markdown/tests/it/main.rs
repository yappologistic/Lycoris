//! Integration tests for the Markdown parser: the render tree for each GitHub extension,
//! untrusted content, and GitHub references in text.

mod github;
mod math;
mod parse;
// Holds a helper outside `#[test]` functions, marked as test code so the test lint
// exceptions apply to it.
#[cfg(test)]
mod references;
// Shared helpers, marked as test code so the test lint exceptions apply to them.
#[cfg(test)]
mod hostile_input;
#[cfg(test)]
mod support;
// Deeply nested math.
#[cfg(test)]
mod math_nesting;
// Image sizes, invariants, and properties that generalise every fixed Markdown bug.
#[cfg(test)]
mod img_dimensions;
#[cfg(test)]
mod invariants;
#[cfg(test)]
mod proptest_bugs;
#[cfg(test)]
mod proptest_invariants;
