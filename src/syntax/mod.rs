//! Rule-agnostic helpers over `syn` syntax trees: span positions, item and statement lines, symbol
//! paths, types, test code, visibility groups, crate-local names, the items that document their
//! signatures, the text of short expressions for messages, block tails and the names that patterns
//! bind.

pub mod blocks;
pub mod crate_names;
pub mod doc_items;
pub mod expr_text;
pub mod item_lines;
pub mod patterns;
pub mod span;
pub mod statement_lines;
pub mod symbol_path;
pub mod test_code;
pub mod types;
pub mod visibility;
