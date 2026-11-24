//! Rule-agnostic helpers over `syn` syntax trees: span positions, item lines, symbol paths, types,
//! declared types, fn return types, test code, visibility groups, crate-local names and the items
//! that document their signatures.

pub mod crate_names;
pub mod declared_types;
pub mod doc_items;
pub mod item_lines;
pub mod return_type;
pub mod span;
pub mod symbol_path;
pub mod test_code;
pub mod types;
pub mod visibility;
