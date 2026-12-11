//! Syntax-level Turtle LSP core (TTL-EDITOR-PLAN.md Part 1B).
//!
//! Sync and transport-agnostic (no I/O, no async, wasm-safe): [`TurtleDoc`] wraps a
//! [`turtle_index::TurtleIndex`] and answers the LSP requests as `lsp_types` values;
//! [`TurtleDocs`] is the per-URI store `dolfin-lsp-core`'s dispatcher routes `.ttl` /
//! `.turtle` documents to. Syntax errors come from `oxttl` (first error only); everything
//! else is derived from the lossless statement index, so it keeps working on broken files.
//! All `Position`s are LSP (line, UTF-16 column).

mod doc;
mod scan;

pub use doc::{TurtleDoc, TurtleDocs, is_turtle_uri};
