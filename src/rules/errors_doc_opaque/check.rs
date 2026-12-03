//! The entry point of the `errors-doc-opaque` rule: the opaque sites of each documented fn, and
//! whether its `# Errors` section has a `Forwarded from values` subsection.

use crate::diagnostic::Diagnostic;
use crate::diagnostic::counted;
use crate::diagnostic::join_words;
use crate::doc::doc_lines;
use crate::file_context::FileContext;
use crate::rules::RuleId;
use crate::rules::errors_doc::body;
use crate::rules::errors_doc::body::BodyFacts;
use crate::rules::errors_doc::body::OpaqueSite;
use crate::rules::errors_doc::errors_section;
use crate::rules::errors_doc::errors_section::ErrorsSection;
use crate::rules::errors_doc::errors_section::SectionShape;
use crate::rules::errors_doc::errors_section::SubsectionKind;
use crate::rules::errors_doc::file_index::FileIndex;
use crate::rules::errors_doc::items;
use crate::rules::errors_doc::items::FnItem;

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
    /// For each fn, in this order:
    ///
    /// * A diagnostic at each opaque site of its body, at every depth.
    /// * A diagnostic at the `# Errors` header if a statement-level suppression confirms some
    ///   opaque site at the fn's own depth, and the section has no `Forwarded from values`
    ///   subsection.
    /// * A diagnostic at the `Forwarded from values` header if the section has one, but no opaque
    ///   site at the fn's own depth is confirmed.
    ///
    /// The fn's own depth is its body, the closures it runs in place, the `let` closures it calls
    /// by name in a return position and the async blocks it awaits directly. Each diagnostic's
    /// anchor span is the whole fn, and none has a fn header, so only a suppression that covers a
    /// site's statement confirms the site.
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
            if fn_item.block.is_none() {
                continue;
            }
            let Some(section) = errors_section::parse(&doc_lines::collect(fn_item.attrs)) else {
                continue;
            };
            let facts = body::scan(&fn_item, &file_index);
            diagnostics.extend(
                facts
                    .opaque_sites
                    .iter()
                    .map(site_diagnostic)
                    .chain(presence_diagnostic(&fn_item, &section, &facts, context))
                    .map(|diagnostic| diagnostic.with_anchor(fn_item.anchor)),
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

/// Checks that `section`, the `# Errors` section of `fn_item`, has a `Forwarded from values`
/// subsection exactly when a statement-level suppression confirms some opaque site of `facts` at
/// the fn's own depth, as `context` decides. A subsection header whose title only resembles
/// `Forwarded from values`, which `errors-doc` reports, counts as one.
///
/// # Returns
///
/// The diagnostic of a missing or unneeded subsection, before its anchor is set, or [`None`] if the
/// section has the subsection exactly when it needs one.
fn presence_diagnostic(
    fn_item: &FnItem<'_>,
    section: &ErrorsSection,
    facts: &BodyFacts,
    context: &FileContext<'_>,
) -> Option<Diagnostic> {
    let fn_name = &fn_item.name;
    let is_confirmed = |opaque_site: &&OpaqueSite| {
        context.is_confirmed(RuleId::ErrorsDocOpaque, opaque_site.position.line)
    };
    let (own_sites, nested_sites): (Vec<&OpaqueSite>, Vec<&OpaqueSite>) = facts
        .opaque_sites
        .iter()
        .partition(|opaque_site| opaque_site.nested_scope.is_none());
    let confirmed_own_sites: Vec<&OpaqueSite> =
        own_sites.iter().copied().filter(is_confirmed).collect();
    let values_heading = SubsectionKind::ForwardedFromValues.heading(section.level);
    let values_header = section
        .subsections
        .iter()
        .find(|subsection| subsection.kind == SubsectionKind::ForwardedFromValues);
    let message = match values_header {
        None if !confirmed_own_sites.is_empty() => {
            let advice = match section.shape {
                SectionShape::Subsections => "add it as the last subsection",
                SectionShape::NoSubsections { .. } | SectionShape::Empty => "add it",
            };
            format!(
                "`{fn_name}` forwards errors from values at {} on {}, but `{} Errors` has no \
                 `{values_heading}` subsection; {advice}, and describe those errors in it",
                counted(confirmed_own_sites.len(), "confirmed opaque site"),
                lines_phrase(&confirmed_own_sites),
                "#".repeat(section.level)
            )
        }
        Some(_) if confirmed_own_sites.is_empty() => {
            let reason = match own_sites.as_slice() {
                [] => format!(
                    "`{fn_name}` has no opaque site at its own depth, so `{values_heading}` \
                     documents no error that leaves it; remove the subsection"
                ),
                [_] => format!(
                    "`{fn_name}` has `{values_heading}`, but its opaque site at its own depth \
                     isn't confirmed; confirm the site with `// yscope-linter: \
                     allow(errors-doc-opaque): <reason>` on its statement if the subsection \
                     documents its errors, or remove the subsection"
                ),
                _ => format!(
                    "`{fn_name}` has `{values_heading}`, but none of its {} at its own depth is \
                     confirmed; confirm each site whose errors the subsection documents with `// \
                     yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or \
                     remove the subsection",
                    counted(own_sites.len(), "opaque site")
                ),
            };
            let confirmed_nested_sites: Vec<&OpaqueSite> =
                nested_sites.into_iter().filter(is_confirmed).collect();
            format!(
                "{reason}{}",
                nested_sites_note(fn_name, &confirmed_nested_sites)
            )
        }
        None | Some(_) => return None,
    };
    let position = values_header.map_or(section.header, |values_header| values_header.position);
    Some(Diagnostic::new(
        RuleId::ErrorsDocOpaque.into(),
        position,
        message,
    ))
}

/// # Returns
///
/// The note that the errors of `confirmed_nested_sites`, the confirmed opaque sites of `fn_name` in
/// scopes it doesn't run directly, are documented where their values go, or nothing if there are
/// none.
fn nested_sites_note(fn_name: &str, confirmed_nested_sites: &[&OpaqueSite]) -> String {
    match confirmed_nested_sites {
        [] => String::new(),
        [_] => format!(
            " (its confirmed opaque site on {} is in a closure or block that `{fn_name}` doesn't \
             run directly, whose errors are documented where its value goes)",
            lines_phrase(confirmed_nested_sites)
        ),
        _ => format!(
            " (its {} on {} are in closures or blocks that `{fn_name}` doesn't run directly, \
             whose errors are documented where their values go)",
            counted(confirmed_nested_sites.len(), "confirmed opaque site"),
            lines_phrase(confirmed_nested_sites)
        ),
    }
}

/// # Returns
///
/// The distinct lines of `opaque_sites`, which are in source order, such as "line 11" or "lines 11
/// and 14".
fn lines_phrase(opaque_sites: &[&OpaqueSite]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for opaque_site in opaque_sites {
        let line = opaque_site.position.line.to_string();
        if lines.last() != Some(&line) {
            lines.push(line);
        }
    }
    let noun = if lines.len() == 1 { "line" } else { "lines" };
    format!("{noun} {}", join_words(&lines))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::RuleSet;
    use crate::config::Width;
    use crate::syntax::test_code::TestModuleCache;

    /// The confirmation of an opaque site.
    const ALLOW: &str = "// yscope-linter: allow(errors-doc-opaque): documented";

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

    /// Checks `source_text` as [`checked_with`] does, then applies its suppressions as a run of
    /// only `errors-doc-opaque` does, so that confirmed sites drop out.
    ///
    /// # Returns
    ///
    /// Each diagnostic left, as `<line>:<column>: <message>` with the kind's code for a diagnostic
    /// of another kind, sorted by position.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse.
    fn finished_with(source_text: &str, skip_tests: bool) -> Vec<String> {
        syn::parse_file(source_text).expect("valid file");
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let diagnostics = Checker::new(skip_tests).check(&context);
        let rule_set: RuleSet = std::iter::once(RuleId::ErrorsDocOpaque).collect();
        let test_skipping_rules = if skip_tests {
            rule_set.clone()
        } else {
            std::iter::empty().collect()
        };
        let mut diagnostics = context.finish(diagnostics, &rule_set, &test_skipping_rules);
        diagnostics.sort_by_key(Diagnostic::position);
        diagnostics
            .iter()
            .map(|diagnostic| {
                let position = diagnostic.position();
                let kind = diagnostic.kind();
                let code = if kind.rule_id() == Some(RuleId::ErrorsDocOpaque) {
                    String::new()
                } else {
                    format!("{} ", kind.code())
                };
                format!(
                    "{}:{}: {code}{}",
                    position.line,
                    position.column,
                    diagnostic.message()
                )
            })
            .collect()
    }

    /// # Returns
    ///
    /// The diagnostics left of `source_text`, as [`finished_with`] formats them without skipping
    /// tests.
    fn finished(source_text: &str) -> Vec<String> {
        finished_with(source_text, false)
    }

    /// # Returns
    ///
    /// A fn named `subject` whose `# Errors` section has a `Forwarded from calls` subsection, then
    /// a `Forwarded from values` subsection if `has_values` is set, and whose body is
    /// `store.open()?;` then `body`. Without the subsection, `body` starts on line 10, and with it,
    /// on line 14.
    fn values_subject(has_values: bool, body: &str) -> String {
        let values = if has_values {
            "///\n/// ## Forwarded from values\n///\n/// * The store's pending errors.\n"
        } else {
            ""
        };
        format!(
            "/// Does things.\n///\n/// # Errors\n///\n/// ## Forwarded from calls\n///\n/// * \
             [`Store::open`]'s errors.\n{values}fn subject(store: &Store) -> Result<(), Error> \
             {{\n    store.open()?;\n{body}}}\n"
        )
    }

    /// # Returns
    ///
    /// The message of a missing `Forwarded from values` subsection in `subject`, for `sites` on
    /// `lines` and the `advice` that fits the section's shape.
    fn missing_message(sites: &str, lines: &str, advice: &str) -> String {
        format!(
            "`subject` forwards errors from values at {sites} on {lines}, but `# Errors` has no \
             `## Forwarded from values` subsection; {advice}, and describe those errors in it"
        )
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
    fn wrapped_calls_and_their_bindings_are_no_sites() {
        for body in [
            "    Box::pin(load()).await?;\n    todo!()\n",
            "    let f = std::pin::pin!(load());\n    f.await?;\n    todo!()\n",
            "    let f = load();\n    Box::pin(f).boxed().await?;\n    todo!()\n",
        ] {
            let source_text = subject(&["[`load`]'s errors."], body);
            assert_eq!(positions(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrapped_values_that_are_not_calls_are_sites() {
        assert_eq!(
            checked(&subject(
                &[],
                "    Box::pin(store.pending).await?;\n    todo!()\n"
            )),
            [
                "6:34: `Box::pin(..).await?` forwards the field `store.pending`, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`"
            ]
        );
        let body = format!("    Box::pin(store.pending).await?; {ALLOW}\n    Ok(())\n");
        assert_eq!(
            finished(&values_subject(false, &body)),
            [format!(
                "3:1: {}",
                missing_message(
                    "1 confirmed opaque site",
                    "line 10",
                    "add it as the last subsection"
                )
            )]
        );
        assert_eq!(finished(&values_subject(true, &body)), Vec::<String>::new());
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
    fn sites_in_unwrapped_closures_and_traced_tasks_are_at_the_fn_depth() {
        for (body, column) in [
            ("    retry(|| { store.pending?; todo!() })\n", 29),
            (
                "    tokio::spawn(async move { store.pending?; Ok(()) }).await??;\n    todo!()\n",
                44,
            ),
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
        let body =
            format!("    retry(|| {{\n        store.pending?; {ALLOW}\n        Ok(())\n    }})\n");
        assert_eq!(
            finished(&values_subject(false, &body)),
            [format!(
                "3:1: {}",
                missing_message(
                    "1 confirmed opaque site",
                    "line 11",
                    "add it as the last subsection"
                )
            )]
        );
        assert_eq!(finished(&values_subject(true, &body)), Vec::<String>::new());
    }

    #[test]
    fn tasks_that_run_a_fn_out_of_scope_are_sites() {
        let compute = "fn compute() -> Result<u8, Error> {\n    Ok(1)\n}\n";
        let run = concat!(
            "/// Computes.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`] if the task panics.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`compute`]'s errors.\n",
            "pub async fn run() -> Result<u8, Error> {\n",
            "    let value = tokio::task::spawn_blocking(compute).await??;\n",
            "    Ok(value)\n",
            "}\n",
        );
        for module in ["#[cfg(test)]\nmod tests", "mod inner"] {
            assert_eq!(
                checked(&format!("{run}{module} {{\n{compute}}}\n")),
                [
                    "13:60: `tokio::task::spawn_blocking(..).await??` forwards the error that the \
                     task itself returns, which `errors-doc` can't attribute; confirm that `# \
                     Errors` documents its errors with `// yscope-linter: \
                     allow(errors-doc-opaque): <reason>` on its statement, or name its source, \
                     such as with `.map_err(..)`"
                ],
                "`{module}`"
            );
        }
        assert_eq!(checked(&format!("{run}{compute}")), Vec::<String>::new());
    }

    #[test]
    fn sites_in_let_closures_called_by_name_are_at_the_fn_depth() {
        assert_eq!(
            checked(&subject(
                &[],
                "    let attempt = || { store.pending?; todo!() };\n    attempt()\n"
            )),
            [
                "6:37: `store.pending?` forwards the field `store.pending`, which `errors-doc` \
                 can't attribute; confirm that `# Errors` documents its errors with `// \
                 yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its \
                 source, such as with `.map_err(..)`"
            ]
        );
        let body = format!(
            "    let attempt = || {{\n        store.pending?; {ALLOW}\n        Ok(())\n    \
             }};\n    attempt()?;\n    Ok(())\n"
        );
        assert_eq!(
            finished(&values_subject(false, &body)),
            [format!(
                "3:1: {}",
                missing_message(
                    "1 confirmed opaque site",
                    "line 11",
                    "add it as the last subsection"
                )
            )]
        );
        assert_eq!(finished(&values_subject(true, &body)), Vec::<String>::new());
    }

    #[test]
    fn sites_of_closures_passed_to_handled_calls_stay_nested() {
        let findings = checked(&subject(
            &[],
            "    let r = retry(|| { store.pending?; Ok(()) });\n    r.ok();\n    todo!()\n",
        ));
        assert_eq!(
            findings,
            [
                "6:37: `store.pending?` forwards the field `store.pending`, in a closure, which \
                 `errors-doc` can't attribute; confirm that its errors are documented where they \
                 go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, \
                 or name its source, such as with `.map_err(..)`"
            ]
        );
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
    fn sections_without_subsections_still_gate_opaque_sites() {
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
        let unconfirmed = subject(&[], "    store.pending?;\n    todo!()\n");
        let missing = values_subject(false, &format!("    store.pending?; {ALLOW}\n    Ok(())\n"));
        let unneeded = values_subject(true, "    store.pending?;\n    Ok(())\n");
        for (source_text, last_line, num_findings) in
            [(unconfirmed, 8, 1), (missing, 12, 2), (unneeded, 16, 2)]
        {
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
            let anchor = crate::line_ranges::LineSpan::new(1, last_line).expect("valid span");
            assert_eq!(spans, vec![(anchor, None); num_findings], "`{source_text}`");
        }
    }

    #[test]
    fn confirmed_sites_at_the_fn_depth_need_forwarded_from_values() {
        let missing = |sites: &str, lines: &str| {
            format!(
                "3:1: {}",
                missing_message(sites, lines, "add it as the last subsection")
            )
        };
        for (body, expected) in [
            (
                format!("    store.pending?; {ALLOW}\n    Ok(())\n"),
                missing("1 confirmed opaque site", "line 10"),
            ),
            (
                format!(
                    "    {ALLOW}\n    store\n        .pending?;\n    store.other?; // \
                     yscope-linter: allow(DOC005): documented\n    Ok(())\n"
                ),
                missing("2 confirmed opaque sites", "lines 12 and 13"),
            ),
            (
                format!("    handle.await??; {ALLOW}\n    Ok(())\n"),
                missing("2 confirmed opaque sites", "line 10"),
            ),
            (
                format!(
                    "    std::thread::scope(|_| {{\n        store.pending?; {ALLOW}\n        \
                     Ok(())\n    }})\n"
                ),
                missing("1 confirmed opaque site", "line 11"),
            ),
            (
                format!(
                    "    async {{\n        store.pending?; {ALLOW}\n        Ok(())\n    }}\n    \
                     .await\n"
                ),
                missing("1 confirmed opaque site", "line 11"),
            ),
            (
                format!(
                    "    tokio::select! {{\n        r = read_more() => {{\n            r?; \
                     {ALLOW}\n        }}\n        () = stop() => {{}}\n    }}\n    Ok(())\n"
                ),
                missing("1 confirmed opaque site", "line 12"),
            ),
        ] {
            assert_eq!(
                finished(&values_subject(false, &body)),
                [expected],
                "`{body}`"
            );
            assert_eq!(
                finished(&values_subject(true, &body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn tail_async_blocks_of_future_returning_fns_are_at_the_fn_depth() {
        let source_text = format!(
            "/// Does things.\n///\n/// # Errors\n///\n/// ## Forwarded from calls\n///\n/// * \
             [`Store::open`]'s errors.\nfn subject(store: Store) -> impl Future<Output = \
             Result<(), Error>> {{\n    async move {{\n        store.open().await?;\n        \
             store.pending?; {ALLOW}\n        Ok(())\n    }}\n}}\n"
        );
        assert_eq!(
            finished(&source_text),
            [format!(
                "3:1: {}",
                missing_message(
                    "1 confirmed opaque site",
                    "line 11",
                    "add it as the last subsection"
                )
            )]
        );
    }

    #[test]
    fn unconfirmed_and_nested_sites_need_no_forwarded_from_values() {
        assert_eq!(
            finished(&values_subject(false, "    Ok(())\n")),
            Vec::<String>::new()
        );
        assert_eq!(
            positions(&values_subject(false, "    store.pending?;\n    Ok(())\n")),
            ["10:18"]
        );
        let nested = format!(
            "    let items = cursor.map(|res| {{\n        res?; {ALLOW}\n        Ok(())\n    \
             }});\n    tokio::spawn(async move {{\n        store.pending?; {ALLOW}\n        \
             Ok(())\n    }});\n    let attempt = || {{\n        store.pending?; {ALLOW}\n        \
             open()\n    }};\n    attempt().ok();\n    Ok(())\n"
        );
        assert_eq!(
            finished(&values_subject(false, &nested)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn broad_suppressions_confirm_no_site_for_forwarded_from_values() {
        let header_allow = format!(
            "{ALLOW}\n{}",
            values_subject(false, "    store.pending?;\n    Ok(())\n")
        );
        let findings = finished(&header_allow);
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(findings[0].starts_with("1:1: LNT002 "), "{findings:?}");
        assert!(
            findings[1].starts_with("11:18: `store.pending?`"),
            "{findings:?}"
        );
        let set_allow = values_subject(
            false,
            "    store.pending?; // yscope-linter: allow(DOC): documented\n    Ok(())\n",
        );
        let findings = finished(&set_allow);
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(
            findings[0].starts_with("10:18: `store.pending?`"),
            "{findings:?}"
        );
        assert!(findings[1].starts_with("10:21: LNT002 "), "{findings:?}");
    }

    #[test]
    fn forwarded_from_values_without_a_confirmed_site_at_the_fn_depth_is_unneeded() {
        let no_site = "9:1: `subject` has no opaque site at its own depth, so `## Forwarded from \
                       values` documents no error that leaves it; remove the subsection";
        assert_eq!(finished(&values_subject(true, "    Ok(())\n")), [no_site]);
        assert_eq!(
            finished(&values_subject(true, "    store.pending?;\n    Ok(())\n")),
            [
                "9:1: `subject` has `## Forwarded from values`, but its opaque site at its own \
                 depth isn't confirmed; confirm the site with `// yscope-linter: \
                 allow(errors-doc-opaque): <reason>` on its statement if the subsection documents \
                 its errors, or remove the subsection",
                "14:18: `store.pending?` forwards the field `store.pending`, which `errors-doc` \
                 can't attribute; confirm that `# Errors` documents its errors with `// \
                 yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its \
                 source, such as with `.map_err(..)`",
            ]
        );
        let two_sites = finished(&values_subject(
            true,
            "    store.pending?;\n    store.other?;\n    Ok(())\n",
        ));
        assert_eq!(
            two_sites[0],
            "9:1: `subject` has `## Forwarded from values`, but none of its 2 opaque sites at its \
             own depth is confirmed; confirm each site whose errors the subsection documents with \
             `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or remove \
             the subsection"
        );
        let nested = format!(
            "    let items = cursor.map(|res| {{\n        res?; {ALLOW}\n        Ok(())\n    \
             }});\n    Ok(())\n"
        );
        assert_eq!(
            finished(&values_subject(true, &nested)),
            [format!(
                "{no_site} (its confirmed opaque site on line 15 is in a closure or block that \
                 `subject` doesn't run directly, whose errors are documented where its value goes)"
            )]
        );
        let let_closure = format!(
            "    let attempt = || {{\n        store.pending?; {ALLOW}\n        open()\n    \
             }};\n    let spawned = tokio::spawn(async move {{\n        store.other?; \
             {ALLOW}\n        Ok(())\n    }});\n    attempt().ok();\n    Ok(())\n"
        );
        assert_eq!(
            finished(&values_subject(true, &let_closure)),
            [format!(
                "{no_site} (its 2 confirmed opaque sites on lines 15 and 19 are in closures or \
                 blocks that `subject` doesn't run directly, whose errors are documented where \
                 their values go)"
            )]
        );
        let header_allow = format!(
            "{ALLOW}\n{}",
            values_subject(true, "    store.pending?;\n    Ok(())\n")
        );
        let findings = finished(&header_allow);
        assert_eq!(findings.len(), 3, "{findings:?}");
        assert!(findings[0].starts_with("1:1: LNT002 "), "{findings:?}");
        assert!(
            findings[1].starts_with("10:1: `subject` has `## Forwarded from values`, but its"),
            "{findings:?}"
        );
        assert!(
            findings[2].starts_with("15:18: `store.pending?`"),
            "{findings:?}"
        );
    }

    #[test]
    fn uses_of_error_factories_are_no_sites() {
        for body in
            [
                "    let too_large = || Error::TooLarge;\n    \
                 store.find().ok_or_else(too_large)?;\n    Ok(())\n",
                "    let too_large = || Error::TooLarge;\n    if store.full() {\n        return \
                 Err(too_large());\n    }\n    Ok(())\n",
            ]
        {
            assert_eq!(
                finished(&values_subject(false, body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
        assert_eq!(
            finished(
                &values_subject(
                    false,
                    "    let invalid = || self.invalid();\n    \
                     store.find().ok_or_else(invalid)?;\n    Ok(())\n"
                )
            ),
            [
                "11:37: `store.find().ok_or_else(..)?` forwards an error that `invalid` builds, \
                 which `errors-doc` can't attribute; confirm that `# Errors` documents its errors \
                 with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or \
                 name its source, such as with `.map_err(..)`"
            ]
        );
        let confirmed = format!(
            "    let too_large = || Error::TooLarge;\n    store.find().ok_or_else(too_large)?; \
             {ALLOW}\n    Ok(())\n"
        );
        assert_eq!(
            finished(&values_subject(true, &confirmed)),
            [
                "9:1: `subject` has no opaque site at its own depth, so `## Forwarded from \
                 values` documents no error that leaves it; remove the subsection",
                "15:42: LNT003 this suppression of errors-doc-opaque covers no finding on line \
                 15; remove it",
            ]
        );
    }

    #[test]
    fn builders_whose_body_errors_doc_cant_read_passed_by_name_are_no_sites() {
        let source_text = |allow: &str| {
            format!(
                "/// Picks.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// * \
                 [`Error`] returned from `not_found` if a value is missing.\n/// * [`Error`] \
                 returned from [`errors::missing`] if the third value is missing.\nfn \
                 subject(values: &[Option<u8>; 3], not_found: impl Fn() -> Error) -> Result<u8, \
                 Error> {{\n    let first = values[0].ok_or_else(&not_found)?;{allow}\n    let \
                 second = values[1].ok_or_else(not_found)?;\n    let third = \
                 values[2].ok_or_else(errors::missing)?;\n    Ok(first + second + third)\n}}\n"
            )
        };
        assert_eq!(finished(&source_text("")), Vec::<String>::new());
        assert_eq!(
            finished(&source_text(&format!(" {ALLOW}"))),
            [
                "10:52: LNT003 this suppression of errors-doc-opaque covers no finding on line \
                 10; remove it"
            ]
        );
    }

    #[test]
    fn every_section_shape_without_forwarded_from_values_needs_it() {
        for (doc, advice) in [
            (
                "/// Returns an error if:\n///\n/// * Forwards [`Store::open`]'s return values on \
                 failure.\n",
                "add it",
            ),
            ("/// Fails when the store does.\n", "add it"),
            ("", "add it"),
        ] {
            let source_text = format!(
                "/// Does things.\n///\n/// # Errors\n///\n{doc}fn subject(store: &Store) -> \
                 Result<(), Error> {{\n    store.pending?; {ALLOW}\n    Ok(())\n}}\n"
            );
            let line = source_text
                .lines()
                .position(|line| line.contains("store.pending?"))
                .expect("the site has a line")
                + 1;
            assert_eq!(
                finished(&source_text),
                [format!(
                    "3:1: {}",
                    missing_message("1 confirmed opaque site", &format!("line {line}"), advice)
                )],
                "`{doc}`"
            );
        }
    }

    #[test]
    fn misspelled_or_wrongly_placed_forwarded_from_values_headers_count_as_present() {
        for header in ["## Forwarded From Values:", "### Forwarded from values"] {
            let source_text =
                values_subject(true, &format!("    store.pending?; {ALLOW}\n    Ok(())\n"))
                    .replace("## Forwarded from values", header);
            assert_eq!(finished(&source_text), Vec::<String>::new(), "`{header}`");
        }
    }

    #[test]
    fn messages_name_the_headings_of_the_sections_level() {
        let source_text =
            values_subject(false, &format!("    store.pending?; {ALLOW}\n    Ok(())\n"))
                .replace("/// # Errors", "/// ## Errors")
                .replace(
                    "/// ## Forwarded from calls",
                    "/// ### Forwarded from calls",
                );
        assert_eq!(
            finished(&source_text),
            [
                "3:1: `subject` forwards errors from values at 1 confirmed opaque site on line \
                 10, but `## Errors` has no `### Forwarded from values` subsection; add it as the \
                 last subsection, and describe those errors in it"
            ]
        );
    }

    #[test]
    fn trait_declarations_are_skipped_and_default_methods_are_checked() {
        let declaration =
            "trait T {\n    /// Does things.\n    ///\n    /// # Errors\n    ///\n    /// ## \
             Forwarded from values\n    ///\n    /// * The pending errors.\n    fn subject(&self) \
             -> Result<(), Error>;\n}\n";
        assert_eq!(finished(declaration), Vec::<String>::new());
        let default_method = format!(
            "trait T {{\n    /// Does things.\n    ///\n    /// # Errors\n    ///\n    /// ## \
             Returned directly\n    ///\n    /// * [`Error::A`] if a.\n    fn subject(&self) -> \
             Result<(), Error> {{\n        self.pending?; {ALLOW}\n        Err(Error::A)\n    \
             }}\n}}\n"
        );
        assert_eq!(
            finished(&default_method),
            [format!(
                "4:5: {}",
                missing_message(
                    "1 confirmed opaque site",
                    "line 10",
                    "add it as the last subsection"
                )
            )]
        );
    }

    #[test]
    fn test_code_needs_forwarded_from_values_only_when_tests_are_checked() {
        let doc = "/// Checks.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// * \
                   [`E::A`] if a.\n";
        let source_text = format!(
            "{doc}#[test]\nfn checks() -> Result<(), E> {{\n    value?; {ALLOW}\n    \
             Ok(())\n}}\n#[cfg(test)]\nmod tests {{\n{}    fn helper() -> Result<(), E> \
             {{\n        value?; {ALLOW}\n        Ok(())\n    }}\n}}\n",
            doc.replace("///", "    ///")
        );
        let missing = |fn_name: &str, line: usize| {
            missing_message(
                "1 confirmed opaque site",
                &format!("line {line}"),
                "add it as the last subsection",
            )
            .replace("`subject`", &format!("`{fn_name}`"))
        };
        assert_eq!(
            finished_with(&source_text, false),
            [
                format!("3:1: {}", missing("checks", 10)),
                format!("17:5: {}", missing("helper", 23)),
            ]
        );
        assert_eq!(checked_with(&source_text, true), Vec::<String>::new());
    }

    #[test]
    fn context_calls_with_other_arities_are_no_sites() {
        let source_text = concat!(
            "impl Job {\n",
            "    fn context(&self) -> Context {\n",
            "        Context::job(self.id)\n",
            "    }\n",
            "\n",
            "    /// Hits the hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Hooks::hit`]'s errors.\n",
            "    async fn hit(&self) -> Result<(), Error> {\n",
            "        self.hooks.hit(|| self.context()).await?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn untraced_timed_out_handles_stay_sites() {
        let source_text = concat!(
            "/// Waits for the task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`timeout`]'s errors.\n",
            "pub async fn wait(d: Duration, h: JoinHandle<anyhow::Result<()>>) -> \
             anyhow::Result<()> {\n",
            "    timeout(d, h).await???;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:25: `timeout(..).await??` forwards the error inside the value of \
                 `timeout(..)`, which `errors-doc` can't attribute; confirm that `# Errors` \
                 documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` \
                 on its statement, or name its source, such as with `.map_err(..)`",
                "9:26: `timeout(..).await???` forwards the error inside the value of \
                 `timeout(..).await?`, which `errors-doc` can't attribute; confirm that `# \
                 Errors` documents its errors with `// yscope-linter: allow(errors-doc-opaque): \
                 <reason>` on its statement, or name its source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn let_bound_join_results_of_traced_tasks_are_no_sites() {
        let source_text = concat!(
            "/// Loads the record in a task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub async fn load_in_task() -> Result<Record, Error> {\n",
            "    let failure = tokio::spawn(async move { load().await });\n",
            "    let r = failure.await.expect(\"no panic\");\n",
            "    r\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn let_bound_join_results_of_untraced_handles_stay_sites() {
        let source_text = concat!(
            "/// Waits for the task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub async fn wait(handle: JoinHandle<Result<Record, Error>>) -> Result<Record, \
             Error> {\n",
            "    check()?;\n",
            "    let r = handle.await.expect(\"no panic\");\n",
            "    r\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:5: `r` returns `r`, bound from `handle.await.expect(..)`, which `errors-doc` \
                 can't attribute; confirm that `# Errors` documents its errors with `// \
                 yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its \
                 source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn ok_bindings_of_traced_timeouts_are_no_sites() {
        let source_text = concat!(
            "/// Loads the record within the deadline.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if the load times out.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub async fn load_in_time(d: Duration) -> anyhow::Result<Record> {\n",
            "    let record = match timeout(d, async { load().await }).await {\n",
            "        Ok(r) => r?,\n",
            "        Err(_) => bail!(\"timed out\"),\n",
            "    };\n",
            "    Ok(record)\n",
            "}\n",
            "\n",
            "/// Loads the record within the deadline.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if the load times out.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub async fn load_or_fail(d: Duration) -> anyhow::Result<Record> {\n",
            "    if let Ok(r) = timeout(d, load()).await {\n",
            "        return r;\n",
            "    }\n",
            "    bail!(\"timed out\")\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn ok_bindings_of_untraced_futures_and_task_handles_stay_sites() {
        let source_text = concat!(
            "/// Waits for the reply.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if the reply times out.\n",
            "pub async fn wait(&mut self, d: Duration) -> anyhow::Result<Reply> {\n",
            "    let reply = match timeout(d, &mut self.reply).await {\n",
            "        Ok(r) => r?,\n",
            "        Err(_) => bail!(\"timed out\"),\n",
            "    };\n",
            "    Ok(reply)\n",
            "}\n",
            "\n",
            "/// Waits for the task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if the wait times out.\n",
            "pub async fn wait_spawned(d: Duration) -> anyhow::Result<Reply> {\n",
            "    let reply = match timeout(d, tokio::spawn(work())).await {\n",
            "        Ok(r) => r?,\n",
            "        Err(_) => bail!(\"timed out\"),\n",
            "    };\n",
            "    Ok(reply)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:19: `r?` forwards a value bound by a pattern of `timeout(..).await`, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`",
                "25:19: `r?` forwards a value bound by a pattern of `timeout(..).await`, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn bindings_of_values_that_are_always_ok_are_no_sites() {
        let source_text = concat!(
            "/// Counts the items.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub fn count(items: &[u8], wide: bool) -> Result<usize, Outer> {\n",
            "    check(items)?;\n",
            "    let len: Result<usize, Inner> = Ok(items.len());\n",
            "    let width: Result<usize, Inner> = if wide { Ok(2) } else { Ok(1) };\n",
            "    let depth: Result<usize, Inner> = match items.first() {\n",
            "        Some(_) => Ok(1),\n",
            "        None => { Ok(0) }\n",
            "    };\n",
            "    Ok(len? * width? + depth?)\n",
            "}\n",
            "\n",
            "/// Counts the items.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub fn count_all(items: &[u8]) -> Result<usize, Outer> {\n",
            "    check(items)?;\n",
            "    let len = Ok(items.len());\n",
            "    len\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn bindings_of_values_that_may_be_errors_stay_sites() {
        let source_text = concat!(
            "/// Loads the size.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn size(cached: bool) -> Result<u8, Outer> {\n",
            "    let r = if cached { Ok(1) } else { load(2) };\n",
            "    Ok(r?)\n",
            "}\n",
            "\n",
            "/// Runs the steps.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub fn run_steps(steps: &[Step]) -> Result<(), Error> {\n",
            "    check(steps)?;\n",
            "    let mut result = Ok(());\n",
            "    for step in steps {\n",
            "        if let Err(error) = step.run() {\n",
            "            result = Err(error);\n",
            "        }\n",
            "    }\n",
            "    result\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:9: `r?` forwards `r`, bound from an `if`, which `errors-doc` can't attribute; \
                 confirm that `# Errors` documents its errors with `// yscope-linter: \
                 allow(errors-doc-opaque): <reason>` on its statement, or name its source, such \
                 as with `.map_err(..)`",
                "28:5: `result` returns an error whose source can't be traced, which `errors-doc` \
                 can't attribute; confirm that `# Errors` documents its errors with `// \
                 yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its \
                 source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn forwarded_from_values_of_an_always_ok_binding_is_unneeded() {
        let confirmed =
            format!("    let r: Result<u8, Inner> = Ok(1);\n    r?; {ALLOW}\n    Ok(())\n");
        assert_eq!(
            finished(&values_subject(true, &confirmed)),
            [
                "9:1: `subject` has no opaque site at its own depth, so `## Forwarded from \
                 values` documents no error that leaves it; remove the subsection",
                "15:9: LNT003 this suppression of errors-doc-opaque covers no finding on line 15; \
                 remove it",
            ]
        );
    }

    #[test]
    fn plain_blocks_bound_with_let_are_no_sites() {
        let source_text = concat!(
            "/// Counts the items.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::A`], as [`Outer`], if the list is closed.\n",
            "pub fn count(closed: bool) -> Result<u8, Outer> {\n",
            "    let r: Result<_, Inner> = {\n",
            "        if closed {\n",
            "            return Err(Inner::A.into());\n",
            "        }\n",
            "        Ok(1)\n",
            "    };\n",
            "    Ok(r?)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn mutable_bindings_of_plain_blocks_stay_sites() {
        let source_text = concat!(
            "/// Loads the record.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn load_record(id: u64) -> Result<Record, Outer> {\n",
            "    let mut loaded = { load(id) };\n",
            "    if loaded.is_err() {\n",
            "        loaded = reload(id);\n",
            "    }\n",
            "    Ok(loaded?)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "13:14: `loaded?` forwards an error whose source can't be traced, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn constructor_paths_bound_with_let_are_no_sites() {
        let source_text = concat!(
            "/// Decodes the wire value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`DecodeError`] if the wire value is empty.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`decode`]'s errors, as [`DecodeError`].\n",
            "pub fn from_wire(wire: &Wire) -> Result<Outcome, DecodeError> {\n",
            "    let to_decode_error = DecodeError::new;\n",
            "    if wire.is_empty() {\n",
            "        return Err(to_decode_error(\"empty\"));\n",
            "    }\n",
            "    decode(wire).map_err(to_decode_error)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn operator_errors_in_return_positions_are_no_sites() {
        let source_text = concat!(
            "/// Reserves the usage.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Usage`] if the total is over the limit.\n",
            "pub fn reserve(reserved: Usage, usage: Usage, limit: Usage) -> Result<(), Usage> {\n",
            "    let total = reserved + usage;\n",
            "    if total > limit {\n",
            "        return Err(total);\n",
            "    }\n",
            "    if usage.is_negative() {\n",
            "        return Err(-usage);\n",
            "    }\n",
            "    Err(limit - reserved)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn operator_errors_at_question_marks_and_converted_stay_sites() {
        let source_text = concat!(
            "/// Reserves the usage.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub fn reserve(reserved: Usage, usage: Usage) -> Result<(), Error> {\n",
            "    check(usage)?;\n",
            "    let total = reserved + usage;\n",
            "    if total.is_over() {\n",
            "        Err(reserved + usage)?;\n",
            "    }\n",
            "    Err(total.into())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:9: `Err(..)` returns an error whose source can't be traced, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`",
                "14:5: `Err(total.into())` returns `total`, whose source can't be traced, which \
                 `errors-doc` can't attribute; confirm that `# Errors` documents its errors with \
                 `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
                 its source, such as with `.map_err(..)`",
            ]
        );
    }

    #[test]
    fn uses_of_a_whole_value_arm_binding_of_a_named_call_are_no_sites() {
        for arm in [
            "        result => { result?; }\n",
            "        result => return result,\n",
            "        result => { result.context(\"writing\")?; }\n",
            "        result @ Err(_) => { result?; }\n",
        ] {
            let body = format!(
                "    match write() {{\n        Err(error) if error.is_pipe() => {{}}\n{arm}    \
                 }}\n    todo!()\n"
            );
            assert_eq!(
                positions(&subject(&["[`write`]'s errors."], &body)),
                Vec::<String>::new(),
                "`{arm}`"
            );
        }
    }

    #[test]
    fn uses_of_an_arm_binding_after_an_arm_catching_every_error_are_sites() {
        let body = "    match write() {\n        Err(_) => {}\n        result => { result?; }\n    \
                    }\n    todo!()\n";
        assert_eq!(
            positions(&subject(&["[`write`]'s errors."], body)),
            ["11:27"]
        );
    }
}
