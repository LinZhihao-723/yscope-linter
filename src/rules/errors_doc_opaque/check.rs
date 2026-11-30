//! The entry point of the `errors-doc-opaque` rule: the opaque sites of each documented fn.

use crate::diagnostic::Diagnostic;
use crate::doc::doc_lines;
use crate::file_context::FileContext;
use crate::rules::RuleId;
use crate::rules::errors_doc::body;
use crate::rules::errors_doc::body::OpaqueSite;
use crate::rules::errors_doc::errors_section;
use crate::rules::errors_doc::file_index::FileIndex;
use crate::rules::errors_doc::items;

/// Checks the opaque error sites of the fns in each file of a run.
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

    /// Checks every fn of one file that `errors-doc` checks with a body: a fn returning a `Result`
    /// whose docstring has a `# Errors` section. The file is skipped as `errors-doc` skips it.
    ///
    /// # Returns
    ///
    /// A diagnostic at each opaque site of each fn's body, at every depth. Each one's anchor span
    /// is the whole fn, and none has a fn header, so only a suppression that covers the site's
    /// statement confirms it.
    pub fn check(&self, context: &FileContext<'_>) -> Vec<Diagnostic> {
        let Some(syntax_tree) = context.syntax_tree(RuleId::ErrorsDocOpaque) else {
            return Vec::new();
        };
        if self.skip_tests && context.is_test_module(RuleId::ErrorsDocOpaque) {
            return Vec::new();
        }
        let mut diagnostics = Vec::new();
        let file_index = FileIndex::build(syntax_tree);
        for fn_item in items::collect(syntax_tree, self.skip_tests) {
            if fn_item.block.is_none()
                || errors_section::parse(&doc_lines::collect(fn_item.attrs)).is_none()
            {
                continue;
            }
            let facts = body::scan(&fn_item, &file_index);
            diagnostics.extend(
                facts
                    .opaque_sites
                    .iter()
                    .map(|opaque_site| site_diagnostic(opaque_site).with_anchor(fn_item.anchor)),
            );
        }
        diagnostics
    }
}

/// # Returns
///
/// The diagnostic of `opaque_site`, before its anchor is set.
fn site_diagnostic(opaque_site: &OpaqueSite) -> Diagnostic {
    let description = &opaque_site.description;
    let message = opaque_site.nested_scope.map_or_else(
        || {
            format!(
                "{description}, which `errors-doc` can't attribute; confirm that `# Errors` \
                 documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` \
                 on its statement, or name its source, such as with `.map_err(..)`"
            )
        },
        |nested_scope| {
            format!(
                "{description}, in {}, which `errors-doc` can't attribute; confirm that its \
                 errors are documented where they go with `// yscope-linter: \
                 allow(errors-doc-opaque): <reason>` on its statement, or name its source, such \
                 as with `.map_err(..)`",
                nested_scope.description()
            )
        },
    );
    Diagnostic::new(
        RuleId::ErrorsDocOpaque.into(),
        opaque_site.position,
        message,
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::Width;
    use crate::syntax::test_code::TestModuleCache;

    /// Checks `source_text` as a file that no other file declares, with a checker that skips test
    /// code if `skip_tests` is set.
    ///
    /// # Returns
    ///
    /// Each diagnostic as `<line>:<column>: <message>`, sorted by position.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse.
    fn checked_with(source_text: &str, skip_tests: bool) -> Vec<String> {
        syn::parse_file(source_text).expect("valid file");
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let mut diagnostics = Checker::new(skip_tests).check(&context);
        diagnostics.sort_by_key(Diagnostic::position);
        diagnostics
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

    /// # Returns
    ///
    /// The findings of `source_text`, as [`checked_with`] formats them without skipping tests.
    fn checked(source_text: &str) -> Vec<String> {
        checked_with(source_text, false)
    }

    /// # Returns
    ///
    /// The positions of the findings of `source_text`, as [`positions_with`] gives them without
    /// skipping tests.
    fn positions(source_text: &str) -> Vec<String> {
        positions_with(source_text, false)
    }

    /// # Returns
    ///
    /// The positions of the diagnostics of `source_text`, checked as [`checked_with`] does with
    /// `skip_tests`, as `<line>:<column>`, sorted.
    fn positions_with(source_text: &str, skip_tests: bool) -> Vec<String> {
        checked_with(source_text, skip_tests)
            .into_iter()
            .map(|finding| {
                finding
                    .split(": ")
                    .next()
                    .expect("a finding has a position")
                    .to_owned()
            })
            .collect()
    }

    /// # Returns
    ///
    /// A fn named `subject` that returns a stream of results, whose `# Errors` section has
    /// `bullets`, or no list if it has none, and whose body is `body`.
    fn subject(bullets: &[&str], body: &str) -> String {
        let mut doc = "/// Does things.\n///\n/// # Errors\n///\n".to_owned();
        if !bullets.is_empty() {
            doc.push_str("/// ## Forwarded from calls\n///\n");
        }
        for bullet in bullets {
            doc.push_str("/// * ");
            doc.push_str(bullet);
            doc.push('\n');
        }
        format!(
            "{doc}fn subject(store: &Store) -> Result<impl Iterator<Item = Result<String, \
             Error>>, Error> {{\n{body}}}\n"
        )
    }

    #[test]
    fn issue_example_reports_its_two_sites() {
        const ISSUE_EXAMPLE_BODY: &str = concat!(
            "    let cursor = store.open()?;\n",
            "    let pending = store.pending;\n",
            "    pending?;\n",
            "    Ok(cursor.map(|res| {\n",
            "        let doc = res?;\n",
            "        Ok(doc.message)\n",
            "    }))\n",
        );
        let source_text = subject(&["[`Store::open`]'s errors."], ISSUE_EXAMPLE_BODY);
        assert_eq!(
            checked(&source_text),
            [
                "11:12: `pending?` forwards `pending`, bound from `store.pending`, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`",
                "13:22: `res?` forwards an item of `cursor`, bound from `store.open()`, in a \
                 closure, which `errors-doc` can't attribute; confirm that its errors are \
                 documented where they go with `// yscope-linter: allow(errors-doc-opaque): \
                 <reason>` on its statement, or name its source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn sites_in_nested_scopes_name_their_scope() {
        for (body, expected) in [
            (
                "    let f = |x: R| { x?; Ok(()) };\n    todo!()\n",
                "6:23: `x?` forwards `x`, a parameter of a closure, in a closure,",
            ),
            (
                "    tokio::spawn(async move { store.pending?; Ok(()) });\n    todo!()\n",
                "6:44: `store.pending?` forwards the field `store.pending`, in an async block,",
            ),
            (
                "    let r: Result<(), E> = try { store.pending? };\n    todo!()\n",
                "6:47: `store.pending?` forwards the field `store.pending`, in a `try` block,",
            ),
            (
                "    let s = stream! { store.pending?; yield 1; };\n    todo!()\n",
                "6:36: `store.pending?` forwards the field `store.pending`, in a `stream!` or \
                 `try_stream!` body,",
            ),
        ] {
            let findings = checked(&subject(&[], body));
            assert_eq!(findings.len(), 1, "`{body}`: {findings:?}");
            assert!(
                findings[0].starts_with(&format!(
                    "{expected} which `errors-doc` can't attribute; confirm that its errors are \
                     documented where they go"
                )),
                "`{body}`: {findings:?}"
            );
        }
    }

    #[test]
    fn forwarding_idioms_are_no_sites() {
        for body in [
            "    match load() {\n        Err(Error::A) => Ok(()),\n        r => r,\n    }\n",
            "    load().or_else(|e| if e.is_a() { Ok(()) } else { Err(e) })\n",
            "    let v = load().map_or_else(|e| Err(e), |v| Ok(v))?;\n    Ok(v)\n",
            "    let r: Result<(), Error> = load();\n    r?;\n    Ok(())\n",
            "    let r = load();\n    let s = r;\n    s\n",
        ] {
            let source_text = subject(&["[`load`]'s errors."], body);
            assert_eq!(positions(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn macros_whose_result_leaves_the_fn_are_no_sites() {
        for body in [
            "    write!(f, \"x\")?;\n    Ok(())\n",
            "    write!(f, \"x\").map_err(Error::Fmt)?;\n    Ok(())\n",
            "    writeln!(f, \"x\")\n",
        ] {
            let source_text = subject(&["[`write!`]'s errors."], body);
            assert_eq!(positions(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn returned_question_mark_values_are_sites_at_the_start_of_the_returned_expression() {
        for (body, site) in [
            ("    handle.await.map_err(Error::Join)?\n", "9:5"),
            (
                "    if a {\n        return outer()?;\n    }\n    Ok(())\n",
                "10:16",
            ),
        ] {
            let source_text = subject(&["[`Error::Join`] if the task panics."], body);
            assert_eq!(positions(&source_text), [site], "`{body}`");
        }
    }

    #[test]
    fn sites_in_in_place_scopes_are_at_the_fn_depth() {
        for (body, column) in [
            (
                "    std::thread::scope(|_| { store.pending?; todo!() })\n",
                43,
            ),
            ("    async { store.pending?; todo!() }.await\n", 26),
        ] {
            assert_eq!(
                checked(&subject(&[], body)),
                [format!(
                    "6:{column}: `store.pending?` forwards the field `store.pending`, which \
                     `errors-doc` can't attribute; confirm that `# Errors` documents its errors \
                     with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its \
                     statement, or name its source, such as with `.map_err(..)`"
                )],
                "`{body}`"
            );
        }
    }

    #[test]
    fn sites_in_unparsable_generator_bodies_are_nested() {
        let body = concat!(
            "    let input = store.open()?;\n",
            "    Ok(async_stream::try_stream! {\n",
            "        for await item in input {\n",
            "            let v = item?;\n",
            "            yield v;\n",
            "        }\n",
            "    })\n",
        );
        let bullets = ["[`Store::open`]'s errors."];
        assert_eq!(
            checked(&subject(&bullets, body)),
            [
                "12:25: a `?` in the unparsed arguments of `async_stream::try_stream!` forwards \
                 an error whose source can't be traced, in a `stream!` or `try_stream!` body, \
                 which `errors-doc` can't attribute; confirm that its errors are documented where \
                 they go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its \
                 statement, or name its source, such as with `.map_err(..)`"
            ]
        );
    }

    #[test]
    fn literal_errors_are_no_sites() {
        let body = concat!(
            "    if store.is_empty() {\n",
            "        return Err(());\n",
            "    }\n",
            "    let first = store.first().ok_or(())?;\n",
            "    Ok(first.items().map(|item| item.ok_or(false)))\n",
        );
        assert_eq!(
            checked(&subject(&["`()` if the store is empty."], body)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn fns_without_an_errors_section_or_a_body_are_not_checked() {
        let undocumented = "fn subject(r: R) -> Result<(), Error> {\n    r?;\n    Ok(())\n}\n";
        assert_eq!(checked(undocumented), Vec::<String>::new());
        let no_errors_section =
            "/// Does things.\nfn subject(r: R) -> Result<(), Error> {\n    r?;\n    Ok(())\n}\n";
        assert_eq!(checked(no_errors_section), Vec::<String>::new());
        let trait_fn = "trait T {\n    /// Does things.\n    ///\n    /// # Errors\n    ///\n    \
                        /// ## Returned directly\n    ///\n    /// * [`Error::A`] if a.\n    fn \
                        subject(&self) -> Result<(), Error>;\n}\n";
        assert_eq!(checked(trait_fn), Vec::<String>::new());
        let ready_future = "/// Does things.\n///\n/// # Errors\n///\n/// ## Returned \
                            directly\n///\n/// * [`Error::A`] if a.\nfn subject(r: R) -> impl \
                            Future<Output = Result<(), Error>> {\n    std::future::ready(r?)\n}\n";
        assert_eq!(checked(ready_future), Vec::<String>::new());
    }

    #[test]
    fn old_format_and_prose_only_sections_still_gate_opaque_sites() {
        for (doc, position) in [
            (
                "/// Returns an error if:\n///\n/// * Forwards [`Store::open`]'s return values on \
                 failure.\n",
                "10:12",
            ),
            ("/// Fails when the store does.\n", "8:12"),
        ] {
            let source_text = format!(
                "/// Does things.\n///\n/// # Errors\n///\n{doc}fn subject(store: &Store) -> \
                 Result<(), Error> {{\n    let pending = store.pending;\n    pending?;\n    \
                 Ok(())\n}}\n"
            );
            assert_eq!(positions(&source_text), [position], "`{doc}`");
        }
    }

    #[test]
    fn test_fns_are_skipped_only_when_tests_are_skipped() {
        let source_text = concat!(
            "/// Checks.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n",
            "/// * [`E::A`] if a.\n#[test]\nfn checks() -> Result<(), E> {\n",
            "    value?;\n    Ok(())\n}\n",
            "#[cfg(test)]\nmod tests {\n    /// Checks.\n    ///\n    /// # Errors\n    ///\n",
            "    /// ## Returned directly\n    ///\n    /// * [`E::A`] if a.\n",
            "    fn helper() -> Result<(), E> {\n        value?;\n        Ok(())\n    }\n}\n",
        );
        assert_eq!(positions_with(source_text, false), ["10:10", "23:14"]);
        assert_eq!(checked_with(source_text, true), Vec::<String>::new());
    }

    #[test]
    fn findings_are_anchored_to_the_whole_fn_without_a_fn_header() {
        let source_text = subject(&[], "    store.pending?;\n    todo!()\n");
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            &source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let spans: Vec<_> = Checker::new(false)
            .check(&context)
            .iter()
            .map(|diagnostic| (diagnostic.anchor(), diagnostic.fn_header()))
            .collect();
        let anchor = crate::line_ranges::LineSpan::new(1, 8).expect("valid span");
        assert_eq!(spans, [(anchor, None)]);
    }
}
