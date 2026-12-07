//! Reading code: search, symbols, overview (outlines) and read (snippets).

pub mod context;
pub mod find_similar;
pub mod impact;
pub mod orient;
pub mod overview;
pub mod paths;
pub mod read;
pub mod search;
#[cfg(feature = "semantic")]
pub mod semantic_search;
pub mod symbols;
pub mod unused;
