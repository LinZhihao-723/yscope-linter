//! The `errors-doc-opaque` rule: every error site whose source `errors-doc` can't name is confirmed
//! with a statement-level suppression.

mod check;

pub use check::Checker;
