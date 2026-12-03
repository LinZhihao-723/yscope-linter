//! The per-file input of the lint rules: a file's path and source, its comments and suppressions,
//! its `syn` syntax tree, parsed on first use, and whether it is an out-of-line test module.

use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use crate::config::RuleSet;
use crate::config::Width;
use crate::diagnostic::Diagnostic;
use crate::diagnostic::DiagnosticKind;
use crate::diagnostic::Position;
use crate::lexer;
use crate::lexer::CommentLine;
use crate::lexer::LexError;
use crate::line_ranges::LineSpan;
use crate::rules::RuleId;
use crate::suppression;
use crate::suppression::ParsedComments;
use crate::suppression::StatementRuleRejection;
use crate::suppression::Suppressions;
use crate::syntax::item_lines;
use crate::syntax::item_lines::ItemLines;
use crate::syntax::span;
use crate::syntax::statement_lines;
use crate::syntax::statement_lines::StatementLines;
use crate::syntax::test_code;
use crate::syntax::test_code::TestModuleCache;
use crate::syntax::test_code::TestModuleVerdict;

/// What the rules see of one file, built once per file and shared by every enabled rule.
///
/// # Type Parameters
///
/// * `'source` - The lifetime of the file's path and text, and of the run's test-module cache.
pub struct FileContext<'source> {
    path: &'source Path,
    source_text: &'source str,
    lex_error: Option<LexError>,
    parsed_comments: ParsedComments,
    syntax_tree: OnceCell<syn::Result<syn::File>>,
    test_module_cache: &'source TestModuleCache,
    test_module_verdict: OnceCell<TestModuleVerdict>,

    /// The header lines of the file's fns, or [`None`] if the file fails to lex or to parse.
    fn_headers: OnceCell<Option<Vec<LineSpan>>>,

    /// The lines of the file's statements, or [`None`] if the file fails to lex or to parse.
    statement_lines: OnceCell<Option<Vec<StatementLines>>>,

    /// The suppressions with the `allow`s in fn headers rejected and own-line `allow`s extended
    /// through their statements, as [`Self::finish`] applies them.
    confirming_suppressions: OnceCell<Suppressions>,

    /// The rules that asked for the syntax tree of a file that `syn` fails to parse.
    rules_skipped_by_parse_error: RefCell<Vec<RuleId>>,

    /// The rules that asked whether the file is a test module when the answer may be wrong.
    rules_unsure_of_test_module: RefCell<Vec<RuleId>>,
}

impl<'source> FileContext<'source> {
    /// Factory function.
    ///
    /// Lexes the file and splits its suppression comments from its other comments, with the lines
    /// that their reasons continue on at the run's `width`. A lex failure keeps the comments before
    /// it.
    ///
    /// # Returns
    ///
    /// The context of the file at `path` whose text is `source_text`, which decides whether the
    /// file is an out-of-line test module with the run's `test_module_cache`.
    pub fn new(
        path: &'source Path,
        source_text: &'source str,
        width: Width,
        test_module_cache: &'source TestModuleCache,
    ) -> Self {
        let lexed = lexer::lex(source_text);
        Self {
            path,
            source_text,
            lex_error: lexed.error,
            parsed_comments: suppression::parse(lexed.comment_lines, lexed.header_end, width),
            syntax_tree: OnceCell::new(),
            test_module_cache,
            test_module_verdict: OnceCell::new(),
            fn_headers: OnceCell::new(),
            statement_lines: OnceCell::new(),
            confirming_suppressions: OnceCell::new(),
            rules_skipped_by_parse_error: RefCell::new(Vec::new()),
            rules_unsure_of_test_module: RefCell::new(Vec::new()),
        }
    }

    /// # Returns
    ///
    /// The comment lines that are neither suppression comments nor lines that their reasons
    /// continue on, in source order.
    pub fn comment_lines(&self) -> &[CommentLine] {
        &self.parsed_comments.comment_lines
    }

    /// Gets the `syn` syntax tree for the rule `rule_id`, parsing the file on the first call.
    ///
    /// If `syn` fails to parse the file, `rule_id` is recorded as skipped, and [`Self::finish`]
    /// reports one `parse-error` diagnostic that names every skipped rule. A file that failed to
    /// lex has no tree either, since its lex failure is already a `parse-error` diagnostic and
    /// `syn` can't parse it.
    ///
    /// # Returns
    ///
    /// The syntax tree, or [`None`] if the file failed to lex or to parse.
    pub fn syntax_tree(&self, rule_id: RuleId) -> Option<&syn::File> {
        let parsed = self.parse()?;
        if parsed.is_err() {
            record(&self.rules_skipped_by_parse_error, rule_id);
        }
        parsed.as_ref().ok()
    }

    /// Gets the `syn` syntax tree for a rule that can do without it, parsing the file on the first
    /// call. Unlike [`Self::syntax_tree`], a parse failure is not reported, since the rule skips
    /// nothing without the tree.
    ///
    /// # Returns
    ///
    /// The syntax tree, or [`None`] if the file failed to lex or to parse.
    pub fn optional_syntax_tree(&self) -> Option<&syn::File> {
        self.parse()?.as_ref().ok()
    }

    /// Decides for the rule `rule_id` whether the file is an out-of-line test module, as
    /// [`TestModuleCache::verdict`] describes. The verdict is computed on the first call.
    ///
    /// If a candidate declaring file can't be read or parsed, `rule_id` is recorded, and
    /// [`Self::finish`] reports one `parse-error` diagnostic at the file's first line that says why
    /// and names every rule that asked.
    ///
    /// # Returns
    ///
    /// Whether the file is an out-of-line test module.
    pub fn is_test_module(&self, rule_id: RuleId) -> bool {
        let verdict = self
            .test_module_verdict
            .get_or_init(|| self.test_module_cache.verdict(self.path));
        if verdict.problem.is_some() {
            record(&self.rules_unsure_of_test_module, rule_id);
        }
        verdict.is_test_module
    }

    /// Decides whether a statement-level `allow` that names `rule_id` by its name or code covers
    /// `line`, for a rule confirmed per statement, as [`Self::finish`] decides it for a diagnostic
    /// without a fn header: an `allow` in a fn's header doesn't count, and an own-line `allow`
    /// covers the statement below it through its end.
    ///
    /// # Returns
    ///
    /// Whether a finding of `rule_id` at `line` is confirmed.
    pub fn is_confirmed(&self, rule_id: RuleId, line: usize) -> bool {
        self.confirming_suppressions
            .get_or_init(|| {
                let mut suppressions = self.parsed_comments.suppressions.clone();
                self.confine_units(
                    &mut suppressions,
                    self.parsed_comments.needs_fn_headers(),
                    &mut Vec::new(),
                );
                suppressions
            })
            .confirms(rule_id, line)
    }

    /// Completes the rules' diagnostics with the ones the file's lexing, parsing and suppressions
    /// produce:
    ///
    /// * A lex failure becomes a `parse-error` diagnostic.
    /// * A `syn` failure that skipped some rule becomes a `parse-error` diagnostic that names the
    ///   skipped rules.
    /// * A test-module verdict that may be wrong becomes a `parse-error` diagnostic at the first
    ///   line, which names the rules that asked for it.
    /// * The items of `allow-item` suppressions are located in the syntax tree, which is parsed
    ///   only if the file has such a suppression. If the file fails to lex or parse, each of them
    ///   is an `invalid-suppression` diagnostic.
    /// * An `allow` in a fn's header, before own-line `allow`s are extended, can't name a rule
    ///   confirmed per statement, and is an `invalid-suppression` diagnostic for each one it names.
    ///   The syntax tree is parsed only if some `allow` names such a rule, by its name or code or
    ///   only by a set. If the file fails to lex or parse, the rule has no findings and nothing is
    ///   reported.
    /// * An own-line `allow` above a statement covers it through its end. The syntax tree is parsed
    ///   only if the file has an own-line `allow` above a line that isn't a comment. If the file
    ///   fails to lex or parse, each such `allow` covers one line, with no diagnostic.
    /// * Suppressions drop the diagnostics they cover, and unused suppressions are reported, as
    ///   [`suppression::Suppressions::apply`] decides with `rule_set`.
    /// * Each malformed or misplaced suppression is an `invalid-suppression` diagnostic, and so is
    ///   a suppression for each rule confirmed per statement that it can't name, if the rule is in
    ///   `rule_set` and the suppression isn't in test code that the rule skips, as
    ///   [`Self::skipped_test_lines`] finds it for a rule in `test_skipping_rules`.
    /// * Each deprecated rule that a suppression names is an `unused-suppression` diagnostic.
    ///
    /// # Returns
    ///
    /// The file's diagnostics, unsorted.
    pub fn finish(
        mut self,
        rule_diagnostics: Vec<Diagnostic>,
        rule_set: &RuleSet,
        test_skipping_rules: &RuleSet,
    ) -> Vec<Diagnostic> {
        let item_lines = self
            .parsed_comments
            .suppressions
            .has_unlocated_items()
            .then(|| self.item_lines());
        let needs_fn_headers = self.parsed_comments.needs_fn_headers();
        let skipped_test_lines = if (needs_fn_headers && self.fn_headers().is_some())
            || !self.parsed_comments.statement_rule_rejections.is_empty()
        {
            self.statement_rules_skipped_test_lines(rule_set, test_skipping_rules)
        } else {
            HashMap::new()
        };
        let meta_diagnostics: Vec<Diagnostic> = self
            .parse_error_diagnostic()
            .into_iter()
            .chain(self.test_module_diagnostic())
            .collect();
        let mut suppressions = std::mem::take(&mut self.parsed_comments.suppressions);
        let mut invalid_suppressions =
            std::mem::take(&mut self.parsed_comments.invalid_suppressions);
        let mut statement_rule_rejections =
            std::mem::take(&mut self.parsed_comments.statement_rule_rejections);
        match item_lines {
            Some(Ok(item_lines)) => {
                invalid_suppressions.extend(suppressions.locate_items(&item_lines));
            }
            Some(Err(reason)) => {
                invalid_suppressions.extend(suppressions.reject_items(&reason));
            }
            None => {}
        }
        self.confine_units(
            &mut suppressions,
            needs_fn_headers,
            &mut statement_rule_rejections,
        );
        invalid_suppressions.extend(
            statement_rule_rejections
                .into_iter()
                .filter(|rejection| {
                    rule_set.contains(rejection.rule_id)
                        && !skipped_test_lines
                            .get(&rejection.rule_id)
                            .is_some_and(|test_items| {
                                test_items
                                    .iter()
                                    .any(|test_item| test_item.covers(rejection))
                            })
                })
                .map(StatementRuleRejection::into_diagnostic),
        );
        let lex_diagnostic = self.lex_error.take().map(|lex_error| {
            Diagnostic::new(
                DiagnosticKind::ParseError,
                Position {
                    line: lex_error.line,
                    column: lex_error.column,
                },
                format!(
                    "unterminated {}; only the comments before it are checked",
                    lex_error.kind
                ),
            )
        });
        let mut diagnostics = suppressions.apply(
            lex_diagnostic
                .into_iter()
                .chain(meta_diagnostics)
                .chain(rule_diagnostics)
                .collect(),
            rule_set,
        );
        diagnostics.extend(invalid_suppressions);
        diagnostics.extend(self.parsed_comments.deprecated_rules);
        diagnostics
    }

    /// Narrows the units of the `allow`s of `suppressions`, which are the file's, to the statements
    /// they confirm:
    ///
    /// * If `needs_fn_headers` is set, an `allow` in a fn's header loses the rules confirmed per
    ///   statement, and each one is added to `rejections`, as
    ///   [`Suppressions::reject_header_statement_rules`] describes.
    /// * Each own-line `allow` above a statement is then extended through the statement's end, as
    ///   [`Suppressions::extend_statements`] describes.
    ///
    /// The syntax tree is parsed only if a step needs it. If the file fails to lex or parse, both
    /// steps change nothing.
    fn confine_units(
        &self,
        suppressions: &mut Suppressions,
        needs_fn_headers: bool,
        rejections: &mut Vec<StatementRuleRejection>,
    ) {
        if needs_fn_headers && let Some(fn_headers) = self.fn_headers() {
            suppressions.reject_header_statement_rules(fn_headers, rejections);
        }
        if suppressions.has_statement_units()
            && let Some(statement_lines) = self.statement_lines()
        {
            suppressions.extend_statements(statement_lines, self.source_text);
        }
    }

    /// Finds the header lines of the file's fns on the first call, as [`item_lines::fn_headers`]
    /// does.
    ///
    /// # Returns
    ///
    /// The header lines, or [`None`] if the file fails to lex or to parse.
    fn fn_headers(&self) -> Option<&[LineSpan]> {
        self.fn_headers
            .get_or_init(|| self.optional_syntax_tree().map(item_lines::fn_headers))
            .as_deref()
    }

    /// Finds the lines of the file's statements on the first call, as [`statement_lines::collect`]
    /// does.
    ///
    /// # Returns
    ///
    /// The statement lines, or [`None`] if the file fails to lex or to parse.
    fn statement_lines(&self) -> Option<&[StatementLines]> {
        self.statement_lines
            .get_or_init(|| self.optional_syntax_tree().map(statement_lines::collect))
            .as_deref()
    }

    /// Finds the lines of the test code that each rule confirmed per statement skips, for the rules
    /// in `rule_set` that are in `test_skipping_rules`, as [`Self::skipped_test_lines`] does.
    ///
    /// # Returns
    ///
    /// The lines, by rule.
    fn statement_rules_skipped_test_lines(
        &self,
        rule_set: &RuleSet,
        test_skipping_rules: &RuleSet,
    ) -> HashMap<RuleId, Vec<SkippedTestItem>> {
        RuleId::ALL
            .into_iter()
            .filter(|rule_id| {
                rule_id.is_confirmed_per_statement()
                    && rule_set.contains(*rule_id)
                    && test_skipping_rules.contains(*rule_id)
            })
            .map(|rule_id| (rule_id, self.skipped_test_lines(rule_id)))
            .collect()
    }

    /// Finds the test code that `rule_id` skips: every line if the file is an out-of-line test
    /// module, as [`Self::is_test_module`] decides, and otherwise each test item that
    /// [`test_code::test_item_lines`] finds, with the own-line `//` comments directly above it,
    /// such as an `allow` in its header.
    ///
    /// # Returns
    ///
    /// The test items, or none if the file fails to lex or to parse.
    fn skipped_test_lines(&self, rule_id: RuleId) -> Vec<SkippedTestItem> {
        let source_lines: Vec<&str> = self.source_text.lines().collect();
        if self.is_test_module(rule_id) {
            return LineSpan::new(1, source_lines.len().max(1))
                .map(|lines| SkippedTestItem {
                    lines,
                    first_comment_line: lines.first(),
                })
                .into_iter()
                .collect();
        }
        let Some(syntax_tree) = self.optional_syntax_tree() else {
            return Vec::new();
        };
        test_code::test_item_lines(syntax_tree)
            .into_iter()
            .map(|item_lines| {
                let lines = item_lines.span;
                let mut first_comment_line = lines.first();
                while first_comment_line > 1
                    && source_lines
                        .get(first_comment_line - 2)
                        .is_some_and(|line| line.trim_start().starts_with("//"))
                {
                    first_comment_line -= 1;
                }
                SkippedTestItem {
                    lines,
                    first_comment_line,
                }
            })
            .collect()
    }

    /// Parses the file with `syn` on the first call.
    ///
    /// # Returns
    ///
    /// The result of parsing the file, or [`None`] if the file failed to lex.
    fn parse(&self) -> Option<&syn::Result<syn::File>> {
        self.lex_error.is_none().then(|| {
            self.syntax_tree
                .get_or_init(|| syn::parse_file(self.source_text))
        })
    }

    /// # Returns
    ///
    /// The `parse-error` diagnostic of a `syn` failure, if some rule was skipped because of it.
    fn parse_error_diagnostic(&self) -> Option<Diagnostic> {
        let skipped_rules = self.rules_skipped_by_parse_error.borrow();
        if skipped_rules.is_empty() {
            return None;
        }
        let Some(Err(parse_error)) = self.syntax_tree.get() else {
            return None;
        };
        let verb = if skipped_rules.len() == 1 {
            "is"
        } else {
            "are"
        };
        Some(Diagnostic::new(
            DiagnosticKind::ParseError,
            span::start_position(parse_error.span()),
            format!(
                "syn failed to parse the file ({parse_error}); {} {verb} skipped",
                joined(&skipped_rules)
            ),
        ))
    }

    /// # Returns
    ///
    /// The `parse-error` diagnostic of a test-module verdict that may be wrong, if some rule asked
    /// for it.
    fn test_module_diagnostic(&self) -> Option<Diagnostic> {
        let unsure_rules = self.rules_unsure_of_test_module.borrow();
        if unsure_rules.is_empty() {
            return None;
        }
        let problem = self.test_module_verdict.get()?.problem.as_ref()?;
        let verb = if unsure_rules.len() == 1 {
            "checks"
        } else {
            "check"
        };
        Some(Diagnostic::new(
            DiagnosticKind::ParseError,
            Position { line: 1, column: 1 },
            format!(
                "can't tell whether this file is a `#[cfg(test)]` module: {problem}; {} {verb} it \
                 as non-test code",
                joined(&unsure_rules)
            ),
        ))
    }

    /// Locates the file's items in its syntax tree.
    ///
    /// # Returns
    ///
    /// The lines of the file's items on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`String`] if the file failed to lex or `syn` fails to parse it, describing the failure.
    fn item_lines(&self) -> Result<Vec<ItemLines>, String> {
        match self.parse() {
            Some(Ok(syntax_tree)) => Ok(item_lines::collect(syntax_tree)),
            Some(Err(parse_error)) => Err(format!("syn failed to parse the file ({parse_error})")),
            None => Err("the file failed to lex".to_owned()),
        }
    }
}

/// A test item that a rule skips.
struct SkippedTestItem {
    lines: LineSpan,

    /// The first line of the own-line `//` comments directly above the item, or the item's first
    /// line if there are none.
    first_comment_line: usize,
}

impl SkippedTestItem {
    /// # Returns
    ///
    /// Whether `rejection` is in the item, or, for an `allow` or `allow-item`, in the comments
    /// directly above it.
    fn covers(&self, rejection: &StatementRuleRejection) -> bool {
        let line = rejection.position().line;
        self.lines.contains(line)
            || (rejection.is_item_scoped()
                && (self.first_comment_line..self.lines.first()).contains(&line))
    }
}

/// Adds `rule_id` to `rule_ids` unless it is already there.
fn record(rule_ids: &RefCell<Vec<RuleId>>, rule_id: RuleId) {
    let mut rule_ids = rule_ids.borrow_mut();
    if !rule_ids.contains(&rule_id) {
        rule_ids.push(rule_id);
    }
}

/// # Returns
///
/// The names of `rule_ids`, in [`RuleId::ALL`] order, separated by `, `.
fn joined(rule_ids: &[RuleId]) -> String {
    RuleId::ALL
        .into_iter()
        .filter(|rule_id| rule_ids.contains(rule_id))
        .map(RuleId::name)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(source_text: &str) -> Vec<(DiagnosticKind, usize, String)> {
        let test_module_cache = TestModuleCache::default();
        FileContext::new(
            Path::new("a.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        )
        .finish(Vec::new(), &RuleSet::all(), &RuleSet::all())
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.kind(),
                diagnostic.position().line,
                diagnostic.message().to_owned(),
            )
        })
        .collect()
    }

    #[test]
    fn allow_item_is_invalid_when_the_file_fails_to_parse_or_lex() {
        let allow_item = "// yscope-linter: allow-item(errors-doc): reason\n";
        assert_eq!(
            finished(&format!("{allow_item}fn f( {{}}\n")),
            [(
                DiagnosticKind::InvalidSuppression,
                1,
                "can't locate the item of this `allow-item` suppression: syn failed to parse the \
                 file (cannot parse string into token stream)"
                    .to_owned()
            )]
        );
        let kinds: Vec<_> = finished(&format!("{allow_item}fn f() {{\n    \"open\n"))
            .into_iter()
            .map(|(kind, line, message)| (kind, line, message.contains("failed to lex")))
            .collect();
        assert_eq!(
            kinds,
            [
                (DiagnosticKind::ParseError, 3, false),
                (DiagnosticKind::InvalidSuppression, 1, true),
            ]
        );
    }

    #[test]
    fn syn_failure_is_one_parse_error_that_names_every_skipped_rule() {
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("a.rs"),
            "fn f( {}\n",
            Width::DEFAULT,
            &test_module_cache,
        );
        for rule_id in [
            RuleId::TypeParamsDoc,
            RuleId::ErrorsDoc,
            RuleId::TypeParamsDoc,
        ] {
            assert!(context.syntax_tree(rule_id).is_none());
        }
        let messages: Vec<String> = context
            .finish(Vec::new(), &RuleSet::all(), &RuleSet::all())
            .iter()
            .map(|diagnostic| format!("{}: {}", diagnostic.kind(), diagnostic.message()))
            .collect();
        assert_eq!(
            messages,
            [
                "LNT001 parse-error: syn failed to parse the file (cannot parse string into token \
                 stream); errors-doc, type-params-doc are skipped"
            ]
        );

        let context = FileContext::new(
            Path::new("a.rs"),
            "fn f( {}\n",
            Width::DEFAULT,
            &test_module_cache,
        );
        assert!(context.syntax_tree(RuleId::SymbolOrder).is_none());
        assert_eq!(
            context.finish(Vec::new(), &RuleSet::all(), &RuleSet::all())[0].message(),
            "syn failed to parse the file (cannot parse string into token stream); symbol-order \
             is skipped"
        );
        assert_eq!(finished("fn f( {}\n"), []);
    }

    #[test]
    fn allow_item_locates_its_item_in_the_lazily_parsed_tree() {
        let source_text = "// yscope-linter: allow-item(errors-doc): reason\nfn f() {}\n";
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("a.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let finding = Diagnostic::new(
            RuleId::ErrorsDoc.into(),
            Position { line: 2, column: 1 },
            "finding".to_owned(),
        );
        assert_eq!(
            context.finish(vec![finding], &RuleSet::all(), &RuleSet::all()),
            []
        );
    }

    #[test]
    fn allow_above_a_statement_is_extended_in_the_lazily_parsed_tree() {
        let source_text =
            "fn f() {\n    // yscope-linter: allow(errors-doc): reason\n    a\n        .b()?;\n}\n";
        let finding = Diagnostic::new(
            RuleId::ErrorsDoc.into(),
            Position {
                line: 4,
                column: 13,
            },
            "finding".to_owned(),
        );
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("a.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        assert_eq!(
            context.finish(vec![finding.clone()], &RuleSet::all(), &RuleSet::all()),
            []
        );

        let source_text = format!("{source_text}\"open\n");
        let context = FileContext::new(
            Path::new("a.rs"),
            &source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let diagnostics: Vec<_> = context
            .finish(vec![finding], &RuleSet::all(), &RuleSet::all())
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.kind(),
                    diagnostic.position().line,
                    diagnostic.message().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            diagnostics,
            [
                (
                    DiagnosticKind::ParseError,
                    6,
                    "unterminated string literal; only the comments before it are checked"
                        .to_owned()
                ),
                (RuleId::ErrorsDoc.into(), 4, "finding".to_owned()),
                (
                    DiagnosticKind::UnusedSuppression,
                    2,
                    "this suppression of errors-doc covers no finding on line 3; remove it"
                        .to_owned()
                ),
            ]
        );
    }

    #[test]
    fn is_confirmed_follows_the_statement_level_allows_of_the_rule() {
        let source_text = concat!(
            "// yscope-linter: allow(errors-doc-opaque): header\n",
            "/// Does things.\n",
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc-opaque): statement\n",
            "    store\n",
            "        .pending?;\n",
            "    other?;\n",
            "    pending?; // yscope-linter: allow(DOC005): trailing\n",
            "    a?; // yscope-linter: allow(DOC): set\n",
            "    b?; // yscope-linter: allow(errors-doc): other rule\n",
            "    // yscope-linter: allow-item(DOC005): item\n",
            "    let c = || d?;\n",
            "    // yscope-linter: allow-start(DOC005): region\n",
            "    e?;\n",
            "    // yscope-linter: allow-end(DOC005)\n",
            "}\n",
            "fn g() { h?; } // yscope-linter: allow(errors-doc-opaque): one-line fn\n",
        );
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("a.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let confirmed: Vec<usize> = (1..=source_text.lines().count())
            .filter(|line| context.is_confirmed(RuleId::ErrorsDocOpaque, *line))
            .collect();
        assert_eq!(confirmed, [5, 6, 8]);
    }
}
