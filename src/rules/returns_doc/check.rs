//! The entry point of the `returns-doc` rule.

use crate::diagnostic::Diagnostic;
use crate::diagnostic::Position;
use crate::doc::doc_lines;
use crate::doc::section;
use crate::file_context::FileContext;
use crate::rules::RuleId;
use crate::syntax::doc_items;
use crate::syntax::doc_items::DocItem;
use crate::syntax::doc_items::DocItemKind;
use crate::syntax::return_type::OkType;
use crate::syntax::return_type::ReturnClassifier;
use crate::syntax::return_type::ReturnKind;

/// Checks that the fns in each file of a run that return a value have a `# Returns` section.
#[derive(Debug)]
pub struct Checker {
    skip_tests: bool,
}

impl Checker {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// A checker that skips `#[test]` fns and `#[cfg(test)]` items if `skip_tests` is set.
    pub const fn new(skip_tests: bool) -> Self {
        Self { skip_tests }
    }

    /// Checks every documented fn of one file but its trait impl methods. A fn that returns a value
    /// must have a `# Returns` section. A fn doesn't return a value if it returns one of these:
    ///
    /// * Unit: no return type, `()` or `!`.
    /// * A `Result` path whose `Ok` type is unit.
    /// * A `Result` path without generic arguments, whose `Ok` type is unknown.
    ///
    /// An `impl Future<Output = R>` return type is classified by `R`.
    ///
    /// The file is skipped if it failed to lex or to parse, or if it is an out-of-line
    /// `#[cfg(test)]` module and tests are skipped.
    ///
    /// # Returns
    ///
    /// A `returns-doc` diagnostic at the first doc line of each fn that returns a value and has no
    /// `# Returns` section. Each one's anchor span is the whole fn, and its fn header is the lines
    /// from the fn's first attribute or doc line through the fn's own first line.
    pub fn check(&self, context: &FileContext<'_>) -> Vec<Diagnostic> {
        let Some(syntax_tree) = context.syntax_tree(RuleId::ReturnsDoc) else {
            return Vec::new();
        };
        if self.skip_tests && context.is_test_module(RuleId::ReturnsDoc) {
            return Vec::new();
        }
        let return_classifier = context.return_classifier(syntax_tree);
        doc_items::collect(syntax_tree, self.skip_tests)
            .iter()
            .filter_map(|doc_item| {
                let position = missing_section_position(doc_item, &return_classifier)?;
                let message = format!(
                    "{} returns a value but its docstring has no `# Returns` section; add one",
                    doc_item.description()
                );
                Some(
                    Diagnostic::new(RuleId::ReturnsDoc.into(), position, message)
                        .with_anchor(doc_item.lines.span)
                        .with_fn_header(doc_item.lines.header),
                )
            })
            .collect()
    }
}

/// # Returns
///
/// The position of the first doc line of `doc_item` if it is a documented fn, other than a trait
/// impl method, that returns a value as `return_classifier` classifies it and has no `# Returns`
/// section, or [`None`] otherwise.
fn missing_section_position(
    doc_item: &DocItem<'_>,
    return_classifier: &ReturnClassifier<'_>,
) -> Option<Position> {
    let (DocItemKind::FreeFn(sig)
    | DocItemKind::InherentMethod(sig)
    | DocItemKind::TraitMethod(sig)) = doc_item.kind
    else {
        return None;
    };
    let returns_value = match return_classifier.classify(&sig.output) {
        ReturnKind::Unit => false,
        ReturnKind::Result(result_return) => result_return.ok_type == OkType::Value,
        ReturnKind::Value => true,
    };
    if !returns_value {
        return None;
    }
    let doc_lines = doc_lines::collect_documented(doc_item.attrs)?;
    section::find(&doc_lines, "Returns")
        .is_none()
        .then_some(doc_lines[0].position)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::syntax::declared_types::PackageTypeCache;
    use crate::syntax::test_code::TestModuleCache;

    const NO_FINDINGS: [String; 0] = [];

    /// Checks `source_text` as a file that no other file declares.
    ///
    /// # Returns
    ///
    /// Each finding as `<line>:<column>: <message>`, sorted by position.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse.
    fn checked(source_text: &str, skip_tests: bool) -> Vec<String> {
        diagnostics(source_text, skip_tests)
            .iter()
            .map(|diagnostic| {
                let position = diagnostic.position();
                format!(
                    "{}:{}: {}",
                    position.line,
                    position.column,
                    diagnostic.message()
                )
            })
            .collect()
    }

    fn diagnostics(source_text: &str, skip_tests: bool) -> Vec<Diagnostic> {
        syn::parse_file(source_text).expect("valid file");
        let test_module_cache = TestModuleCache::default();
        let package_type_cache = PackageTypeCache::default();
        let context = FileContext::new(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            source_text,
            &test_module_cache,
            &package_type_cache,
        );
        let mut diagnostics = Checker::new(skip_tests).check(&context);
        diagnostics.sort_by_key(Diagnostic::position);
        diagnostics
    }

    /// # Returns
    ///
    /// A documented fn named `f` that returns `return_type`, with a `# Returns` section if
    /// `has_section` is set.
    fn documented_fn(return_type: &str, has_section: bool) -> String {
        let section = if has_section {
            "///\n/// # Returns\n///\n/// The value.\n"
        } else {
            ""
        };
        format!("/// Does things.\n{section}fn f() {return_type} {{ todo!() }}\n")
    }

    #[test]
    fn fns_that_return_a_value_need_a_section() {
        let return_types = ["-> Self", "-> Result<u8, E>"];
        for return_type in return_types {
            assert_eq!(
                checked(&documented_fn(return_type, false), false),
                [
                    "1:1: fn `f` returns a value but its docstring has no `# Returns` section; \
                     add one"
                ],
                "{return_type:?}"
            );
            assert_eq!(
                checked(&documented_fn(return_type, true), false),
                NO_FINDINGS,
                "{return_type:?}"
            );
        }
    }

    #[test]
    fn fns_that_return_unit_or_a_result_of_unit_need_no_section_but_may_have_one() {
        let return_types = ["-> ()", "-> Result<(), E>", "-> DbResult"];
        for return_type in return_types {
            for has_section in [false, true] {
                assert_eq!(
                    checked(&documented_fn(return_type, has_section), false),
                    NO_FINDINGS,
                    "{return_type:?}, has_section: {has_section}"
                );
            }
        }
    }

    #[test]
    fn associated_types_and_declared_types_named_like_a_result_are_values() {
        let source_text = concat!(
            "trait Formatter {\n",
            "    type ReadyResult: Default;\n",
            "    /// A.\n",
            "    fn format_ready(&self) -> Self::ReadyResult;\n",
            "}\n",
            "pub struct WorkloadResult { count: usize }\n",
            "/// A.\n",
            "fn run_workload() -> WorkloadResult { WorkloadResult { count: 0 } }\n",
        );
        assert_eq!(
            checked(source_text, false),
            [
                "3:5: trait method `format_ready` returns a value but its docstring has no `# \
                 Returns` section; add one",
                "7:1: fn `run_workload` returns a value but its docstring has no `# Returns` \
                 section; add one",
            ]
        );
    }

    #[test]
    fn async_fns_are_classified_by_their_declared_return_type() {
        let source_text = concat!(
            "/// Loads.\n",
            "async fn load() -> u8 { 1 }\n",
            "/// Saves.\n",
            "async fn save() {}\n",
        );
        assert_eq!(
            checked(source_text, false),
            [
                "1:1: fn `load` returns a value but its docstring has no `# Returns` section; add \
                 one"
            ]
        );
    }

    #[test]
    fn fns_of_every_checked_kind_are_reported_at_the_first_doc_line() {
        let source_text = concat!(
            "trait Tr {\n",
            "    /// A.\n",
            "    fn declared(&self) -> u8;\n",
            "    /// A.\n",
            "    fn provided(&self) -> u8 { 1 }\n",
            "}\n",
            "impl S {\n",
            "    #[inline]\n",
            "    /// A.\n",
            "    fn inherent(&self) -> u8 {\n",
            "        /// A.\n",
            "        fn nested() -> u8 { 1 }\n",
            "        nested()\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text, false),
            [
                "2:5: trait method `declared` returns a value but its docstring has no `# \
                 Returns` section; add one",
                "4:5: trait method `provided` returns a value but its docstring has no `# \
                 Returns` section; add one",
                "9:5: method `inherent` returns a value but its docstring has no `# Returns` \
                 section; add one",
                "11:9: fn `nested` returns a value but its docstring has no `# Returns` section; \
                 add one",
            ]
        );
    }

    #[test]
    fn undocumented_fns_and_trait_impl_methods_are_not_checked() {
        let source_text = concat!(
            "fn undocumented() -> u8 { 1 }\n",
            "///\n",
            "#[doc = \"  \"]\n",
            "fn blank() -> u8 { 1 }\n",
            "impl Tr for S {\n",
            "    /// A.\n",
            "    fn declared(&self) -> u8 { 1 }\n",
            "}\n",
            "/// A struct.\n",
            "struct Value;\n",
        );
        assert_eq!(checked(source_text, false), NO_FINDINGS);
    }

    #[test]
    fn test_code_is_checked_unless_tests_are_skipped() {
        let source_text = concat!(
            "/// A.\n",
            "#[test]\n",
            "fn unit_test() -> u8 { 1 }\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    /// A.\n",
            "    fn helper() -> u8 { 1 }\n",
            "}\n",
            "/// A.\n",
            "fn load() -> u8 { 1 }\n",
        );
        let load_finding =
            "9:1: fn `load` returns a value but its docstring has no `# Returns` section; add one";
        assert_eq!(checked(source_text, true), [load_finding]);
        assert_eq!(
            checked(source_text, false),
            [
                "1:1: fn `unit_test` returns a value but its docstring has no `# Returns` \
                 section; add one",
                "6:5: fn `helper` returns a value but its docstring has no `# Returns` section; \
                 add one",
                load_finding,
            ]
        );
    }

    #[test]
    fn a_misspelled_header_is_no_section() {
        let source_text =
            "/// Loads.\n///\n/// # Return\n///\n/// The value.\nfn load() -> u8 { 1 }\n";
        assert_eq!(
            checked(source_text, false),
            [
                "1:1: fn `load` returns a value but its docstring has no `# Returns` section; add \
                 one"
            ]
        );
    }

    #[test]
    fn diagnostics_are_anchored_to_the_fn_with_its_header() {
        let source_text = concat!(
            "/// A.\n",
            "#[inline]\n",
            "pub fn load()\n",
            "    -> u8 {\n",
            "    1\n",
            "}\n",
        );
        let diagnostics = diagnostics(source_text, false);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.anchor().to_string(),
                    diagnostic.fn_header().map(|header| header.to_string())
                ))
                .collect::<Vec<_>>(),
            [("1-6".to_owned(), Some("1-3".to_owned()))]
        );
    }
}
