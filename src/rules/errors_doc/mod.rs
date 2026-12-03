//! The `errors-doc` rule: the `# Errors` section of a fn's docstring matches the errors its body
//! returns and forwards.

pub(super) mod body;
pub(super) mod errors_section;
pub(super) mod file_index;
pub(super) mod items;

mod check;
mod known_apis;
mod macros;
mod pass_through;
mod resolve;
mod symbol;

pub use check::Checker;
