//! The entry point of the `errors-doc` rule, and the comparison of each fn's `# Errors` section
//! with the facts of its body.

use std::collections::HashMap;
use std::collections::HashSet;

use crate::diagnostic::Diagnostic;
use crate::diagnostic::Position;
use crate::diagnostic::join_words;
use crate::doc::doc_lines;
use crate::file_context::FileContext;
use crate::rules::RuleId;
use crate::rules::errors_doc::body;
use crate::rules::errors_doc::body::BodyFacts;
use crate::rules::errors_doc::body::CallForm;
use crate::rules::errors_doc::body::CalleePath;
use crate::rules::errors_doc::body::CalleeSpellings;
use crate::rules::errors_doc::body::Mapping;
use crate::rules::errors_doc::body::Obligation;
use crate::rules::errors_doc::body::ObligationKind;
use crate::rules::errors_doc::body::Spellings;
use crate::rules::errors_doc::body::mapped_primaries;
use crate::rules::errors_doc::body::mapped_targets;
use crate::rules::errors_doc::errors_section;
use crate::rules::errors_doc::errors_section::BuilderBullet;
use crate::rules::errors_doc::errors_section::BulletStatus;
use crate::rules::errors_doc::errors_section::CallBullet;
use crate::rules::errors_doc::errors_section::DirectBullet;
use crate::rules::errors_doc::errors_section::ErrorsSection;
use crate::rules::errors_doc::errors_section::FormatFindingKind;
use crate::rules::errors_doc::errors_section::IMPLEMENTATIONS_SENTENCE;
use crate::rules::errors_doc::errors_section::RETURNED_FROM;
use crate::rules::errors_doc::errors_section::SectionShape;
use crate::rules::errors_doc::errors_section::SubsectionKind;
use crate::rules::errors_doc::file_index::FileIndex;
use crate::rules::errors_doc::items;
use crate::rules::errors_doc::items::FnItem;
use crate::rules::errors_doc::items::UnfailingFn;
use crate::rules::errors_doc::resolve::PathResolver;
use crate::rules::errors_doc::resolve::ResolvedCallee;
use crate::rules::errors_doc::resolve::ResolvedPath;
use crate::rules::errors_doc::symbol::Keyed;
use crate::rules::errors_doc::symbol::KeyedPath;
use crate::rules::errors_doc::symbol::Pairing;
use crate::rules::errors_doc::symbol::QualifierLinks;
use crate::rules::errors_doc::symbol::pair_by;
use crate::syntax::symbol_path::SymbolPath;
use crate::syntax::symbol_path::is_upper_camel_case;
use crate::syntax::types::ErrorFreeReturn;

/// Checks the `# Errors` sections of the fns in each file of a run.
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

    /// Checks every checkable fn of one file:
    ///
    /// * A docstring without an `# Errors` section but with an `# Errors:` or `# Errors :` header
    ///   gets a finding.
    /// * A trait method declaration's section is a contract, which `contract_findings` checks.
    /// * A fn whose body isn't scanned, such as one that returns an `impl Future` without an async
    ///   tail, gets only the section's format findings.
    /// * Any other fn's section is compared with its body, as `FnCheck::findings` describes.
    /// * A fn whose return type can't carry an error, as [`items::collect_unfailing`] finds it,
    ///   gets one finding for an `# Errors` section, which is stale, as [`stale_section_finding`]
    ///   describes, and none for its format.
    ///
    /// The file is skipped in these cases:
    ///
    /// * The file failed to lex.
    /// * `syn` fails to parse the file. The [`FileContext`] reports a `parse-error` diagnostic.
    /// * The file is an out-of-line `#[cfg(test)]` module and tests are skipped. If a declaring
    ///   file that would decide it can't be read or parsed, the file is checked, and the
    ///   [`FileContext`] reports a `parse-error` diagnostic at its first line that says why.
    ///
    /// # Returns
    ///
    /// An `errors-doc` diagnostic for every mismatch between a fn's `# Errors` section and its
    /// body. Each one's anchor span is the whole fn, and its fn header is the lines from the fn's
    /// first attribute or doc line through its `fn` keyword.
    pub fn check(&self, context: &FileContext<'_>) -> Vec<Diagnostic> {
        let Some(syntax_tree) = context.syntax_tree(RuleId::ErrorsDoc) else {
            return Vec::new();
        };
        if self.skip_tests && context.is_test_module(RuleId::ErrorsDoc) {
            return Vec::new();
        }
        let mut diagnostics = Vec::new();
        let file_index = FileIndex::build(syntax_tree);
        let qualifier_links = file_index.qualifier_links();
        let call_qualifier_links = file_index.call_qualifier_links();
        for fn_item in items::collect(syntax_tree, self.skip_tests) {
            let doc_lines = doc_lines::collect(fn_item.attrs);
            let findings = match errors_section::parse(&doc_lines) {
                Some(section) if fn_item.is_declaration => contract_findings(&fn_item, &section),
                Some(section) if fn_item.block.is_none() => {
                    format_findings(&fn_item, &section, false).collect()
                }
                Some(section) => {
                    let facts = body::scan(&fn_item, &file_index);
                    let resolver = PathResolver::new(&file_index, &fn_item);
                    let fn_check = FnCheck {
                        fn_item: &fn_item,
                        section: &section,
                        facts: &facts,
                        qualifier_links: &qualifier_links,
                        call_qualifier_links: &call_qualifier_links,
                        file_index: &file_index,
                        resolver: &resolver,
                    };
                    fn_check.findings()
                }
                None => errors_section::misspelled_header(&doc_lines)
                    .map(|doc_section| Finding {
                        position: doc_section.header,
                        message: format!(
                            "write the header as `{} Errors`, without the colon",
                            "#".repeat(doc_section.level)
                        ),
                    })
                    .into_iter()
                    .collect(),
            };
            diagnostics.extend(findings.into_iter().map(|finding| {
                Diagnostic::new(RuleId::ErrorsDoc.into(), finding.position, finding.message)
                    .with_anchor(fn_item.anchor)
                    .with_fn_header(fn_item.header)
            }));
        }
        for unfailing_fn in items::collect_unfailing(syntax_tree, self.skip_tests) {
            if let Some(finding) = stale_section_finding(&unfailing_fn) {
                diagnostics.push(
                    Diagnostic::new(RuleId::ErrorsDoc.into(), finding.position, finding.message)
                        .with_anchor(unfailing_fn.anchor)
                        .with_fn_header(unfailing_fn.header),
                );
            }
        }
        diagnostics
    }
}

/// The hint that follows a suggestion with the `<type>` placeholder of a method call on a receiver
/// whose type `errors-doc` can't name.
const TYPE_PLACEHOLDER_HINT: &str = ", with the method's type or trait in place of `<type>`";

/// The placeholder of a type that `errors-doc` can't name in a suggestion.
const TYPE_PLACEHOLDER: &str = "<type>";

/// One mismatch, before it becomes a [`Diagnostic`].
struct Finding {
    position: Position,
    message: String,
}

/// The comparison of one fn's `# Errors` section with its body.
///
/// # Type Parameters
///
/// * `'check` - The lifetime of the fn, its section and the facts compared.
/// * `'ast` - The lifetime of the syntax tree the fn is in.
struct FnCheck<'check, 'ast> {
    fn_item: &'check FnItem<'ast>,
    section: &'check ErrorsSection,
    facts: &'check BodyFacts,
    file_index: &'check FileIndex<'ast>,
    qualifier_links: &'check QualifierLinks,

    /// The qualifier links that pair a call with a bullet in the second pass, as
    /// [`FileIndex::call_qualifier_links`] builds them.
    call_qualifier_links: &'check QualifierLinks,

    resolver: &'check PathResolver<'check, 'ast>,
}

impl FnCheck<'_, '_> {
    /// Compares the section with the body. Each obligation is reported once.
    ///
    /// `Returned directly`, whose bullets are paired by their heads:
    ///
    /// * A `Direct` error needs a bullet whose `as` clause names what it is converted into, as
    ///   [`Self::mapping_requirement`] describes, or none in an `anyhow` fn.
    /// * A `HelperError` needs a bullet for an error of its type, or for any error if the type is
    ///   unknown.
    /// * A bullet that names no such error and doesn't name the fn's own error type is stale,
    ///   unless the body writes what it names somewhere that may be an error of the fn, as
    ///   [`Self::head_mention`] decides. A bullet that names only data of an error the fn builds is
    ///   told so.
    /// * A bullet that names an error the body maps a call's error into, or a function the body
    ///   forwards, documents the call, and is reported for removal beside the call's bullet.
    /// * A well-formed bullet that names an error a `Direct` error is mapped into, and pairs with
    ///   no error, is reported with the bullet that replaces it, as [`Self::mapped_target_finding`]
    ///   describes.
    /// * A well-formed bullet that pairs with nothing and whose `as` clause names a `Direct` error
    ///   is reported once for each such error, which is then documented, as
    ///   [`Self::report_inner_first_bullets`] describes.
    ///
    /// `Forwarded from calls`, whose bullets are paired by their callees:
    ///
    /// * A callee takes one bullet, whatever its `as` clause: a later bullet whose path names the
    ///   same callee as an earlier one's, as [`ResolvedPath::names_same_callee`] decides, is
    ///   reported and pairs with nothing.
    /// * The `Forward`s, `Either`s and `EitherUnknown`s of one callee, as [`CallGroups`] groups
    ///   them, need a bullet whose `as` clause names how the callee's errors are mapped, as
    ///   [`Self::call_requirement`] describes, if they are all mapped the same way into one target,
    ///   and none otherwise. A bullet that another callee's obligation shares, such as a method's,
    ///   may also name how one of its calls is mapped. Each callee is reported missing or
    ///   mismatched once.
    /// * A bullet whose callee no obligation names is stale if [`Self::is_stale_forward`] holds.
    ///
    /// A call bullet whose callee is a code span that names no parameter of the fn documents its
    /// callee and is reported, and so is one that names a `let` closure of the body. A paired
    /// bullet of either subsection whose `as` clause fits none of its obligations is reported, even
    /// when another bullet documents them.
    ///
    /// Placement: a bullet in the other subsection documents what it names and is reported as
    /// misplaced, and so is a head bullet in either subsection for an error that the body maps a
    /// call's error into, or for the function of a call, when the call has no bullet. Beside the
    /// call's bullet, such a head under `Forwarded from calls` is reported for removal. A bullet
    /// with a format finding documents what it names and gets no other finding. A paired bullet
    /// whose `as` clause doesn't fit is reported at the bullet, unless it documents another
    /// obligation, which leaves this one missing.
    ///
    /// A call of a `let` binding of a fn path, such as `fetch(self, a)` after
    /// `let fetch = Self::load;`, gets a finding at the binding's name in the call, which asks for
    /// the fn path to be called directly.
    ///
    /// In an `anyhow` fn, no bullet takes an `as` clause: a well-formed bullet with one documents
    /// what it names, and is reported if it has no other finding.
    ///
    /// A section without subsections in a fn whose body has an error source gets a finding, which
    /// names `Forwarded from values` when the body's only error sources are opaque sites at its own
    /// depth. A stale bullet in a fn with such a site is also told that it may move to
    /// `Forwarded from values`.
    ///
    /// # Returns
    ///
    /// The findings, including the section's format findings.
    fn findings(&self) -> Vec<Finding> {
        let obligations = unique_obligations(&self.facts.obligations);
        let coverage = self.coverage(&obligations);
        let mut state = CheckState::default();
        state.reported_calls.extend(
            coverage
                .duplicate_calls
                .iter()
                .map(|duplicate_call| duplicate_call.duplicate),
        );
        self.report_inner_first_bullets(&obligations, &coverage, &mut state);
        for (obligation_index, obligation) in obligations.iter().enumerate() {
            self.check_obligation(obligation_index, obligation, &coverage, &mut state);
        }
        self.check_builders(&obligations, &coverage, &mut state);

        let mut findings = self.fn_path_binding_call_findings();
        for (bullet_index, bullet) in self.section.direct_bullets.iter().enumerate() {
            if bullet.status == BulletStatus::Misplaced
                && state.reported_directs.insert(bullet_index)
            {
                findings.push(self.misplaced_direct_finding(&obligations, &coverage, bullet_index));
            }
        }
        for (bullet_index, bullet) in self.section.call_bullets.iter().enumerate() {
            if bullet.status == BulletStatus::Misplaced {
                findings.push(Finding {
                    position: bullet.position,
                    message: format!(
                        "\"{}'s errors\" documents a forwarded call; move it to `{}`",
                        bullet.reference(),
                        SubsectionKind::ForwardedFromCalls.title()
                    ),
                });
                state.reported_calls.insert(bullet_index);
            } else if bullet.status == BulletStatus::Placed
                && bullet.is_code_span
                && !self
                    .fn_item
                    .param_names
                    .iter()
                    .any(|param_name| param_name == bullet.callee.last())
                && state.reported_calls.insert(bullet_index)
            {
                let message = if self.names_closure(&bullet.callee) {
                    self.closure_bullet_message(bullet)
                } else {
                    format!(
                        "a code span names a parameter, but `{}` has no parameter `{}`; link the \
                         function, as \"* [`{}`]'s errors.\"",
                        self.fn_item.name, bullet.callee, bullet.callee
                    )
                };
                findings.push(Finding {
                    position: bullet.position,
                    message,
                });
            }
        }
        findings.append(&mut state.findings);
        findings.extend(
            state
                .mapped_placements
                .iter()
                .map(|placement| self.mapped_placement_finding(placement)),
        );
        for mismatch in std::mem::take(&mut state.mismatches) {
            findings.extend(self.mismatch_finding(&obligations, &coverage, &mismatch, &mut state));
        }
        findings.extend(self.duplicate_call_findings(&coverage));
        findings.extend(self.extra_bullet_findings(&obligations, &coverage, &mut state));
        findings.extend(self.stale_findings(&obligations, &coverage, &mut state));
        findings.extend(self.anyhow_as_findings(&state));
        findings.extend(self.no_subsection_finding(&obligations));
        findings.extend(format_findings(
            self.fn_item,
            self.section,
            self.facts.has_own_depth_opaque_site(),
        ));
        findings
    }

    /// # Returns
    ///
    /// The finding of a section without subsections in a fn whose body has an error source, or
    /// [`None`] if there is no such finding. It names `Forwarded from values` when the body's only
    /// error sources are opaque sites at its own depth, which leave `obligations` empty.
    fn no_subsection_finding(&self, obligations: &[&Obligation]) -> Option<Finding> {
        if !matches!(
            self.section.shape,
            SectionShape::NoSubsections { .. } | SectionShape::Empty
        ) || self.facts.is_infallible()
        {
            return None;
        }
        let subsections = if obligations.is_empty()
            && !self.facts.has_literal_error
            && self.facts.fn_path_binding_calls.is_empty()
        {
            format!(
                "the errors of the values it forwards under `{}`",
                self.heading(SubsectionKind::ForwardedFromValues)
            )
        } else {
            format!(
                "its errors under `{}` and `{}`",
                self.heading(SubsectionKind::ReturnedDirectly),
                self.heading(SubsectionKind::ForwardedFromCalls)
            )
        };
        Some(Finding {
            position: self.section.first_content.unwrap_or(self.section.header),
            message: format!(
                "`{}` can fail, but its `# Errors` section has no subsection; document \
                 {subsections}",
                self.fn_item.name
            ),
        })
    }

    /// # Returns
    ///
    /// A finding at each call of a `let` binding of a fn path, which asks for the fn path to be
    /// called directly.
    fn fn_path_binding_call_findings(&self) -> Vec<Finding> {
        self.facts
            .fn_path_binding_calls
            .iter()
            .map(|fn_path_binding_call| Finding {
                position: fn_path_binding_call.position,
                message: format!(
                    "`{}` calls `{}` through `{}`, a `let` binding that `errors-doc` doesn't \
                     follow; call `{}` directly",
                    self.fn_item.name,
                    fn_path_binding_call.path,
                    fn_path_binding_call.name,
                    fn_path_binding_call.path
                ),
            })
            .collect()
    }

    /// Reports the well-formed direct bullets whose `as` clause names a `Direct` error, such as
    /// ``[`Inner::X`], as [`Outer::V`]`` for `Err(Outer::V(Inner::X))`, while their head pairs with
    /// no error, mapped error or callee, and documents no `HelperError`. Each such bullet gets a
    /// finding for each error its `as` clause names, which asks for the error's outermost
    /// constructor as the head, and is recorded as reported in `state`. The errors are recorded as
    /// respelled, so that they aren't also missing.
    fn report_inner_first_bullets(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        state: &mut CheckState,
    ) {
        let helper_bullets: HashSet<usize> = obligations
            .iter()
            .filter_map(|obligation| match &obligation.kind {
                ObligationKind::HelperError { error_type, .. } => {
                    Some(self.bullets_of_error_type(error_type.as_ref()))
                }
                _ => None,
            })
            .flatten()
            .collect();
        for (bullet_index, bullet) in self.section.direct_bullets.iter().enumerate() {
            let Some(as_targets) = bullet.as_targets.as_deref() else {
                continue;
            };
            if bullet.status != BulletStatus::Placed
                || coverage.directs.paired_docs.contains(&bullet_index)
                || coverage.mapped.paired_docs.contains(&bullet_index)
                || coverage.callee_heads.paired_docs.contains(&bullet_index)
                || helper_bullets.contains(&bullet_index)
            {
                continue;
            }
            for (obligation_index, obligation) in obligations.iter().enumerate() {
                let ObligationKind::Direct { error, mapping } = &obligation.kind else {
                    continue;
                };
                let is_named = as_targets.iter().any(|target| {
                    error
                        .paths()
                        .iter()
                        .any(|path| self.paths_match(path, target))
                });
                if !is_named {
                    continue;
                }
                let requirement = self.mapping_requirement(mapping);
                state.findings.push(Finding {
                    position: bullet.position,
                    message: format!(
                        "{}, but its bullet names [`{}`] and {}; name the error by its outermost \
                         constructor, as \"{}\"{}",
                        self.describe_direct(error, mapping, &requirement, true),
                        bullet.head,
                        describe_as_clause(Some(as_targets)),
                        direct_suggestion(error.primary(), &requirement),
                        placeholder_hint(&requirement)
                    ),
                });
                state.reported_directs.insert(bullet_index);
                state.respelled_directs.insert(obligation_index);
            }
        }
    }

    /// Checks the `ReturnedFrom` obligations against the builder bullets, whose `returned from`
    /// clause names a builder, and records the findings in `state`. A builder bullet names an
    /// obligation's builder as [`Self::names_builder`] decides, and documents it if it isn't well
    /// formed, or if its head and its `as` clause fit, as [`Self::documents_builder`] decides. An
    /// obligation that no bullet documents is checked by [`Self::check_undocumented_builder`], and
    /// the builder bullets are then checked by [`Self::builder_bullet_findings`].
    fn check_builders(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        state: &mut CheckState,
    ) {
        let bullets = &self.section.builder_bullets;
        let built_errors: Vec<BuiltError<'_>> = obligations
            .iter()
            .filter_map(|obligation| match &obligation.kind {
                ObligationKind::ReturnedFrom {
                    builder,
                    error_type,
                    mapping,
                } => Some(BuiltError {
                    builder,
                    error_type: error_type.as_ref(),
                    mapping,
                    position: obligation.position,
                }),
                _ => None,
            })
            .collect();
        let candidates: Vec<Vec<usize>> = built_errors
            .iter()
            .map(|built_error| {
                (0..bullets.len())
                    .filter(|bullet_index| {
                        self.names_builder(&bullets[*bullet_index], built_error.builder)
                    })
                    .collect()
            })
            .collect();
        let mut builder_check = BuilderCheck {
            named: candidates.iter().flatten().copied().collect(),
            ..BuilderCheck::default()
        };
        let mut documented = Vec::with_capacity(built_errors.len());
        for (built_error, candidates) in built_errors.iter().zip(&candidates) {
            let documenting: Vec<usize> = candidates
                .iter()
                .copied()
                .filter(|bullet_index| self.documents_builder(&bullets[*bullet_index], built_error))
                .collect();
            documented.push(!documenting.is_empty());
            builder_check.used.extend(documenting);
        }
        for ((built_error, candidates), is_documented) in
            built_errors.iter().zip(&candidates).zip(documented)
        {
            if !is_documented {
                self.check_undocumented_builder(
                    built_error,
                    candidates,
                    coverage,
                    &mut builder_check,
                    state,
                );
            }
        }
        state
            .findings
            .extend(self.builder_bullet_findings(&builder_check));
    }

    /// Checks `built_error`, which no builder bullet documents, while `candidates` name its
    /// builder, and records the bullets it reports or adopts in `builder_check`, and its finding in
    /// `state`:
    ///
    /// * If some bullet names its builder, the first one that documents no other obligation and has
    ///   no finding is reported with the bullet to write. It is missing if there is none.
    /// * Otherwise it takes, in this order: the first well-formed builder bullet that names no
    ///   builder of the body, whose head fits, which is reported for its clause; the first direct
    ///   bullet in the old form without the clause, as [`Self::old_builder_bullet`] finds it, which
    ///   is reported with the clause to add if it is well formed. It is missing if there is none.
    fn check_undocumented_builder(
        &self,
        built_error: &BuiltError<'_>,
        candidates: &[usize],
        coverage: &Coverage,
        builder_check: &mut BuilderCheck,
        state: &mut CheckState,
    ) {
        let bullets = &self.section.builder_bullets;
        if !candidates.is_empty() {
            let mismatched = candidates.iter().copied().find(|bullet_index| {
                !builder_check.used.contains(bullet_index)
                    && !builder_check.reported.contains(bullet_index)
            });
            let finding = mismatched.map_or_else(
                || self.missing_builder_finding(built_error),
                |bullet_index| {
                    builder_check.reported.insert(bullet_index);
                    self.builder_mismatch_finding(built_error, &bullets[bullet_index])
                },
            );
            state.findings.push(finding);
            return;
        }
        let wrong_clause = (0..bullets.len()).find(|bullet_index| {
            let bullet = &bullets[*bullet_index];
            bullet.status == BulletStatus::Placed
                && !builder_check.named.contains(bullet_index)
                && !builder_check.reported.contains(bullet_index)
                && !self.names_nested_builder(bullet)
                && self.fits_builder_head(built_error.error_type, &bullet.head)
        });
        if let Some(bullet_index) = wrong_clause {
            builder_check.reported.insert(bullet_index);
            let bullet = &bullets[bullet_index];
            state.findings.push(Finding {
                position: bullet.position,
                message: format!(
                    "{}, but its bullet says \"returned from {}\"; write \"{}\"{}",
                    self.describe_built(built_error),
                    bullet.builder_reference(),
                    self.builder_suggestion(built_error),
                    self.builder_hint(built_error)
                ),
            });
            return;
        }
        let Some(bullet_index) =
            self.old_builder_bullet(built_error, coverage, builder_check, state)
        else {
            state
                .findings
                .push(self.missing_builder_finding(built_error));
            return;
        };
        builder_check.adopted_directs.insert(bullet_index);
        let bullet = &self.section.direct_bullets[bullet_index];
        if bullet.status == BulletStatus::Placed {
            state.reported_directs.insert(bullet_index);
            state.findings.push(Finding {
                position: bullet.position,
                message: format!(
                    "{}, but its bullet has no `{}` clause; write \"{}\"{}",
                    self.describe_built(built_error),
                    RETURNED_FROM.trim_start(),
                    self.builder_suggestion(built_error),
                    self.builder_hint(built_error)
                ),
            });
        }
    }

    /// # Returns
    ///
    /// The first direct bullet, in bullet order, that may be the old form of the bullet of
    /// `built_error`, without a `returned from` clause: a bullet whose head fits as
    /// [`Self::fits_old_builder_head`] decides, which `builder_check` records as adopted by no
    /// other obligation, and which documents nothing else and has no finding in `state` or
    /// `coverage`, or [`None`] if there is none.
    fn old_builder_bullet(
        &self,
        built_error: &BuiltError<'_>,
        coverage: &Coverage,
        builder_check: &BuilderCheck,
        state: &CheckState,
    ) -> Option<usize> {
        (0..self.section.direct_bullets.len()).find(|bullet_index| {
            !builder_check.adopted_directs.contains(bullet_index)
                && !state.paired_directs.contains(bullet_index)
                && !state.reported_directs.contains(bullet_index)
                && !coverage.mapped.paired_docs.contains(bullet_index)
                && !coverage.callee_heads.paired_docs.contains(bullet_index)
                && self.fits_old_builder_head(
                    built_error.error_type,
                    &self.section.direct_bullets[*bullet_index].head,
                )
        })
    }

    /// Finds the builder bullets that `builder_check` doesn't record as reported, but that have a
    /// finding:
    ///
    /// * One under `Forwarded from calls`, which documents what it names, is told to move.
    /// * A well-formed one that names no builder of the body is stale, unless it names a builder of
    ///   an error that leaves a closure or an async block of the body.
    /// * A well-formed one that names a fn in a code span is told to link it.
    /// * In an `anyhow` fn, a well-formed one with an `as` clause is told to drop it.
    ///
    /// # Returns
    ///
    /// A finding for each such bullet.
    fn builder_bullet_findings(&self, builder_check: &BuilderCheck) -> Vec<Finding> {
        let fn_name = &self.fn_item.name;
        let mut findings = Vec::new();
        for (bullet_index, bullet) in self.section.builder_bullets.iter().enumerate() {
            if builder_check.reported.contains(&bullet_index) {
                continue;
            }
            let message = match bullet.status {
                BulletStatus::Misplaced => format!(
                    "{} documents an error rather than a forwarded call; move it to `{}`",
                    bullet.quoted(),
                    SubsectionKind::ReturnedDirectly.title()
                ),
                BulletStatus::Placed
                    if !builder_check.named.contains(&bullet_index)
                        && !self.names_nested_builder(bullet) =>
                {
                    format!(
                        "\"{}\" names `{}` as the builder of an error, but `{fn_name}` returns no \
                         error that `{}` builds; remove the bullet, or, for a fn of this file or \
                         a `let` closure, name the variant it builds",
                        bullet.quoted(),
                        bullet.builder,
                        bullet.builder
                    )
                }
                BulletStatus::Placed
                    if builder_check.named.contains(&bullet_index)
                        && bullet.is_code_span
                        && !self
                            .fn_item
                            .param_names
                            .iter()
                            .any(|param_name| param_name == bullet.builder.last()) =>
                {
                    format!(
                        "a code span names a parameter, but `{fn_name}` has no parameter `{}`; \
                         link the function, as \"{}\"",
                        bullet.builder,
                        builder_bullet_suggestion(
                            &bullet.head.to_string(),
                            &format!("[`{}`]", bullet.builder),
                            &errors_section::quoted_as_clause(bullet.as_targets.as_deref())
                        )
                    )
                }
                BulletStatus::Placed if self.fn_item.is_anyhow && bullet.as_targets.is_some() => {
                    anyhow_as_message(
                        fn_name,
                        &bullet.quoted(),
                        &builder_bullet_suggestion(
                            &bullet.head.to_string(),
                            &bullet.builder_reference(),
                            "",
                        ),
                    )
                }
                BulletStatus::Placed | BulletStatus::Malformed => continue,
            };
            findings.push(Finding {
                position: bullet.position,
                message,
            });
        }
        findings
    }

    /// # Returns
    ///
    /// Whether the clause of `bullet` names `builder`: a callable parameter in a code span of its
    /// name, or a fn in a link or a code span whose path documents the call, as
    /// [`Self::documents_callee`] decides.
    fn names_builder(&self, bullet: &BuilderBullet, builder: &CalleePath) -> bool {
        match builder.form {
            CallForm::Local => bullet.is_code_span && bullet.builder == builder.path,
            CallForm::Path
            | CallForm::Generic
            | CallForm::Method
            | CallForm::SelfMethod
            | CallForm::OwnMethod => self.documents_callee(
                builder,
                &self.resolved_bullet(&bullet.builder, bullet.is_builder_rooted),
            ),
        }
    }

    /// # Returns
    ///
    /// Whether the clause of `bullet` names the builder of an error that leaves a closure or an
    /// async block of the body, as [`Self::names_builder`] decides.
    fn names_nested_builder(&self, bullet: &BuilderBullet) -> bool {
        self.facts
            .nested_builders
            .iter()
            .any(|nested_builder| self.names_builder(bullet, nested_builder))
    }

    /// # Returns
    ///
    /// Whether `bullet`, which names the builder of `built_error`, documents it: it isn't well
    /// formed, or its head fits the error's type, as [`Self::fits_builder_head`] decides, and its
    /// `as` clause fits the error's mapping.
    fn documents_builder(&self, bullet: &BuilderBullet, built_error: &BuiltError<'_>) -> bool {
        bullet.status != BulletStatus::Placed
            || (self.fits_builder_head(built_error.error_type, &bullet.head)
                && self.fits(
                    bullet.as_targets.as_deref(),
                    &self.builder_requirement(built_error),
                ))
    }

    /// # Returns
    ///
    /// Whether `head` names an error of `error_type`, the type or one of its variants, or any error
    /// if the type is unknown.
    fn fits_builder_head(&self, error_type: Option<&SymbolPath>, head: &SymbolPath) -> bool {
        error_type.is_none_or(|error_type| self.names_type_or_variant(error_type, head))
    }

    /// # Returns
    ///
    /// Whether `head`, the head of a direct bullet without a `returned from` clause, may be the old
    /// form of the bullet of an error of `error_type`: it names the type, the fn's own error type
    /// or a variant of either, or anything if the error's type is unknown.
    fn fits_old_builder_head(&self, error_type: Option<&SymbolPath>, head: &SymbolPath) -> bool {
        self.fits_builder_head(error_type, head)
            || self
                .fn_item
                .own_error_type
                .as_ref()
                .is_some_and(|own_error_type| self.names_type_or_variant(own_error_type, head))
    }

    /// # Returns
    ///
    /// What the `as` clause of the bullet of `built_error` must say, as
    /// [`Self::mapping_requirement`] describes for its mapping.
    fn builder_requirement(&self, built_error: &BuiltError<'_>) -> AsRequirement {
        self.mapping_requirement(built_error.mapping)
    }

    /// # Returns
    ///
    /// The description of `built_error` for messages, such as
    /// ``"`f` returns the error that `not_found` builds, converted into [`Error`]"``.
    fn describe_built(&self, built_error: &BuiltError<'_>) -> String {
        format!(
            "`{}` returns the error that `{}` builds{}",
            self.fn_item.name,
            built_error.builder.display(),
            self.describe_mapping(
                None,
                built_error.mapping,
                &self.builder_requirement(built_error),
                false
            )
        )
    }

    /// # Returns
    ///
    /// The finding of `built_error`, which no bullet documents, at its obligation.
    fn missing_builder_finding(&self, built_error: &BuiltError<'_>) -> Finding {
        Finding {
            position: built_error.position,
            message: format!(
                "{}, but `{}` has no bullet for it; add \"{}\"{}",
                self.describe_built(built_error),
                SubsectionKind::ReturnedDirectly.title(),
                self.builder_suggestion(built_error),
                self.builder_hint(built_error)
            ),
        }
    }

    /// # Returns
    ///
    /// The finding of `bullet`, which names the builder of `built_error` but doesn't document it,
    /// at the bullet: its head if it doesn't fit, and its `as` clause otherwise.
    fn builder_mismatch_finding(
        &self,
        built_error: &BuiltError<'_>,
        bullet: &BuilderBullet,
    ) -> Finding {
        let requirement = self.builder_requirement(built_error);
        let mismatch = match built_error.error_type {
            Some(error_type) if !self.fits_builder_head(Some(error_type), &bullet.head) => {
                format!(
                    "`{}` returns the error that `{}` builds, of type [`{error_type}`]{}, but its \
                     bullet names [`{}`]",
                    self.fn_item.name,
                    built_error.builder.display(),
                    self.describe_mapping(None, built_error.mapping, &requirement, false),
                    bullet.head
                )
            }
            _ => format!(
                "{}, but its bullet {}",
                self.describe_built(built_error),
                describe_mismatched_as_clause(bullet.as_targets.as_deref(), &requirement)
            ),
        };
        Finding {
            position: bullet.position,
            message: format!(
                "{mismatch}; write \"{}\"{}",
                self.builder_suggestion(built_error),
                self.builder_hint(built_error)
            ),
        }
    }

    /// # Returns
    ///
    /// The bullet that documents `built_error`, such as
    /// ``* [`Inner`] returned from `too_large`, as [`Error`], if ...``. Its head is the error's
    /// type, else the type of a constructor fn `Type::ctor`, else the placeholder `<type>`. Its
    /// builder is a code span for a callable parameter and a link otherwise.
    fn builder_suggestion(&self, built_error: &BuiltError<'_>) -> String {
        let builder = built_error.builder;
        let reference = if builder.form == CallForm::Local {
            format!("`{}`", builder.path)
        } else {
            format!("[`{}`]", builder.suggested())
        };
        let head = suggested_builder_head(built_error)
            .map_or_else(|| TYPE_PLACEHOLDER.to_owned(), |head| head.to_string());
        builder_bullet_suggestion(
            &head,
            &reference,
            &as_clause_text(&self.builder_requirement(built_error)),
        )
    }

    /// # Returns
    ///
    /// The hints that follow the suggestion of [`Self::builder_suggestion`] for `built_error`: for
    /// the `<type>` placeholder of its head, and for the `[..]` placeholder of its `as` clause.
    fn builder_hint(&self, built_error: &BuiltError<'_>) -> String {
        let type_hint = if suggested_builder_head(built_error).is_none() {
            format!(
                ", with the type that `{}` returns in place of `{TYPE_PLACEHOLDER}`",
                built_error.builder.display()
            )
        } else {
            String::new()
        };
        format!(
            "{type_hint}{}",
            placeholder_hint(&self.builder_requirement(built_error))
        )
    }

    /// Checks one obligation against the bullets it is paired with, records the bullets that
    /// document it in `state`, and records a finding or a mismatch if none does.
    fn check_obligation(
        &self,
        obligation_index: usize,
        obligation: &Obligation,
        coverage: &Coverage,
        state: &mut CheckState,
    ) {
        let error_bullets = |error_index: usize| -> Vec<usize> {
            let key = ErrorKey {
                obligation_index,
                error_index,
            };
            sorted_docs(&coverage.directs, key)
        };
        let call_bullets = sorted_docs(&coverage.calls, obligation_index);
        match &obligation.kind {
            ObligationKind::Direct { error, mapping } => {
                let bullets = error_bullets(0);
                state.paired_directs.extend(&bullets);
                if bullets.is_empty() {
                    if state.respelled_directs.contains(&obligation_index) {
                        return;
                    }
                    let finding = self
                        .mapped_target_finding(error, mapping, coverage, state)
                        .unwrap_or_else(|| self.missing_direct_finding(obligation, error, mapping));
                    state.findings.push(finding);
                    return;
                }
                let documenting: Vec<usize> = bullets
                    .iter()
                    .copied()
                    .filter(|bullet_index| self.documents_direct(*bullet_index, mapping))
                    .collect();
                if documenting.is_empty() {
                    state.mismatches.push(Mismatch {
                        obligation_index,
                        bullets: MismatchedBullets::Direct {
                            bullet_indices: bullets,
                        },
                    });
                }
                state.documenting_directs.extend(documenting);
            }
            ObligationKind::HelperError { error_type, .. } => {
                let bullets = self.bullets_of_error_type(error_type.as_ref());
                if bullets.is_empty() {
                    state
                        .findings
                        .extend(self.missing_helper_finding(obligation));
                }
                state.paired_directs.extend(&bullets);
                state.documenting_directs.extend(&bullets);
            }
            ObligationKind::ReturnedFrom { .. } => {}
            ObligationKind::Forward { .. }
            | ObligationKind::Either { .. }
            | ObligationKind::EitherUnknown { .. } => {
                if !self.check_call_bullets(
                    obligation_index,
                    obligation,
                    &call_bullets,
                    coverage,
                    state,
                ) && call_bullets.is_empty()
                {
                    self.check_call_without_bullet(obligation_index, obligation, coverage, state);
                }
            }
        }
    }

    /// Checks a `Forward`, an `Either` or an `EitherUnknown` that no call bullet is paired with. It
    /// is documented by a misplaced head as [`Self::record_mapped_placement`] and
    /// [`Self::record_callee_placement`] find it. Otherwise it is missing.
    fn check_call_without_bullet(
        &self,
        obligation_index: usize,
        obligation: &Obligation,
        coverage: &Coverage,
        state: &mut CheckState,
    ) {
        if self.record_mapped_placement(obligation_index, obligation, coverage, state) {
            return;
        }
        if self.record_callee_placement(obligation_index, coverage, state) {
            return;
        }
        let finding = self.missing_call_finding(obligation_index, obligation, coverage, state);
        state.findings.extend(finding);
    }

    /// Checks the callee side of an obligation against `call_bullets`, the call bullets paired with
    /// it, recording the ones that document it in `state`, and a mismatch of its callee's group if
    /// none does and the group has none yet. A bullet documents it when it isn't well formed, when
    /// its `as` clause fits the group's requirement, or, if the bullet is shared as
    /// [`Self::is_shared_call_bullet`] decides, when its `as` clause fits the obligation's own
    /// requirement.
    ///
    /// # Returns
    ///
    /// Whether a bullet documents the obligation.
    fn check_call_bullets(
        &self,
        obligation_index: usize,
        obligation: &Obligation,
        call_bullets: &[usize],
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> bool {
        let Some((group_index, group)) = coverage.groups.group(obligation_index) else {
            return false;
        };
        let Some(requirement) = self.call_requirement(&obligation.kind) else {
            return false;
        };
        let documenting: Vec<usize> = call_bullets
            .iter()
            .copied()
            .filter(|bullet_index| {
                let bullet = &self.section.call_bullets[*bullet_index];
                let as_targets = bullet.as_targets.as_deref();
                bullet.status != BulletStatus::Placed
                    || self.fits(as_targets, group.requirement())
                    || (self.is_shared_call_bullet(&coverage.calls, *bullet_index)
                        && self.fits(as_targets, &requirement))
            })
            .collect();
        if !documenting.is_empty() {
            state.documenting_calls.extend(documenting);
            return true;
        }
        if !call_bullets.is_empty() && state.mismatched_groups.insert(group_index) {
            state.mismatches.push(Mismatch {
                obligation_index,
                bullets: MismatchedBullets::Call {
                    bullet_indices: call_bullets.to_vec(),
                },
            });
        }
        false
    }

    /// # Returns
    ///
    /// Whether the call bullet at `bullet_index` is shared: an obligation paired with it in `calls`
    /// is also paired with another well-formed call bullet.
    fn is_shared_call_bullet(&self, calls: &Pairing<usize, usize>, bullet_index: usize) -> bool {
        sorted_facts(calls, bullet_index)
            .into_iter()
            .any(|obligation_index| {
                sorted_docs(calls, obligation_index)
                    .into_iter()
                    .any(|other_index| {
                        other_index != bullet_index
                            && self.section.call_bullets[other_index].status == BulletStatus::Placed
                    })
            })
    }

    /// # Returns
    ///
    /// Whether the direct bullet at `bullet_index` documents a `Direct` error mapped by `mapping`:
    /// it is well formed and its `as` clause fits, or it isn't, and documents what it names.
    fn documents_direct(&self, bullet_index: usize, mapping: &Mapping) -> bool {
        let bullet = &self.section.direct_bullets[bullet_index];
        bullet.status != BulletStatus::Placed
            || self.fits(
                bullet.as_targets.as_deref(),
                &self.mapping_requirement(mapping),
            )
    }

    /// Pairs the body's errors with the heads of the direct bullets, with the two-pass rule of
    /// [`crate::rules::errors_doc::symbol::SymbolScope::pair`], and its callees with the call
    /// bullets and with the direct bullets whose head names a function, as [`Self::pair_calls`]
    /// pairs them. The call bullets that [`Self::duplicate_call_bullets`] finds pair with nothing,
    /// and the call obligations are grouped by callee, as [`Self::call_groups`] groups them.
    ///
    /// # Returns
    ///
    /// The pairings, the duplicate call bullets and the callee groups.
    fn coverage(&self, obligations: &[&Obligation]) -> Coverage {
        let scope = &self.fn_item.scope;
        let keyed_errors = |is_mapped: bool| -> Vec<KeyedPath<'_, ErrorKey>> {
            obligations
                .iter()
                .enumerate()
                .flat_map(move |(obligation_index, obligation)| {
                    let errors = if is_mapped {
                        obligation.kind.mapped_errors()
                    } else if matches!(obligation.kind, ObligationKind::Either { .. }) {
                        &[]
                    } else {
                        obligation.kind.errors()
                    };
                    errors
                        .iter()
                        .enumerate()
                        .flat_map(move |(error_index, error)| {
                            error.paths().iter().map(move |path| KeyedPath {
                                key: ErrorKey {
                                    obligation_index,
                                    error_index,
                                },
                                item: path,
                            })
                        })
                })
                .collect()
        };
        let direct_docs: Vec<KeyedPath<'_, usize>> = self
            .section
            .direct_bullets
            .iter()
            .enumerate()
            .map(|(bullet_index, bullet)| KeyedPath {
                key: bullet_index,
                item: &bullet.head,
            })
            .collect();
        let callee_facts: Vec<Keyed<usize, ResolvedCallee<'_>>> = obligations
            .iter()
            .enumerate()
            .flat_map(|(obligation_index, obligation)| {
                obligation
                    .kind
                    .callee()
                    .into_iter()
                    .flat_map(CalleeSpellings::paths)
                    .map(move |callee_path| Keyed {
                        key: obligation_index,
                        item: self.resolved_callee(callee_path),
                    })
            })
            .collect();
        let call_docs: Vec<Keyed<usize, ResolvedPath<'_>>> = self
            .section
            .call_bullets
            .iter()
            .enumerate()
            .map(|(bullet_index, bullet)| Keyed {
                key: bullet_index,
                item: self.resolved_bullet(&bullet.callee, bullet.is_rooted),
            })
            .collect();
        let function_heads: Vec<Keyed<usize, ResolvedPath<'_>>> = self
            .section
            .direct_bullets
            .iter()
            .enumerate()
            .filter(|(_, bullet)| !is_upper_camel_case(bullet.head.last()))
            .map(|(bullet_index, bullet)| Keyed {
                key: bullet_index,
                item: self.resolved_bullet(&bullet.head, bullet.is_rooted),
            })
            .collect();
        let mut calls = self.pair_calls(&callee_facts, &call_docs);
        let duplicate_calls = self.duplicate_call_bullets(&call_docs);
        for duplicate_call in &duplicate_calls {
            calls.paired_docs.remove(&duplicate_call.duplicate);
            calls
                .pairs
                .retain(|(_, doc_key)| *doc_key != duplicate_call.duplicate);
        }
        let groups = self.call_groups(obligations, &calls);
        Coverage {
            directs: scope.pair(&keyed_errors(false), &direct_docs, self.qualifier_links),
            mapped: scope.pair(&keyed_errors(true), &direct_docs, self.qualifier_links),
            calls,
            callee_heads: self.pair_calls(&callee_facts, &function_heads),
            duplicate_calls,
            groups,
        }
    }

    /// Finds each well-formed call bullet whose path names the same callee as an earlier
    /// well-formed bullet's path, as [`ResolvedPath::names_same_callee`] decides, with both bullets
    /// links or both code spans, whatever their `as` clauses.
    ///
    /// # Returns
    ///
    /// Each such bullet, in bullet order, with the first bullet for its callee.
    fn duplicate_call_bullets(
        &self,
        call_docs: &[Keyed<usize, ResolvedPath<'_>>],
    ) -> Vec<DuplicateCall> {
        let mut firsts: Vec<&Keyed<usize, ResolvedPath<'_>>> = Vec::new();
        let mut duplicate_calls = Vec::new();
        for call_doc in call_docs {
            let bullet = &self.section.call_bullets[call_doc.key];
            if bullet.status != BulletStatus::Placed {
                continue;
            }
            let first = firsts.iter().find(|first| {
                self.section.call_bullets[first.key].is_code_span == bullet.is_code_span
                    && first.item.names_same_callee(&call_doc.item)
            });
            match first {
                Some(first) => duplicate_calls.push(DuplicateCall {
                    duplicate: call_doc.key,
                    first: first.key,
                }),
                None => firsts.push(call_doc),
            }
        }
        duplicate_calls
    }

    /// Groups the call obligations by callee. Two are in one group, closed transitively, when:
    ///
    /// * They pair with a common call bullet in `calls`.
    /// * Their primary callees are suggested with the same path, as [`CalleePath::suggested`] gives
    ///   it.
    /// * One primary callee is a call written as a path, and a bullet with its path would document
    ///   the other, as [`Self::documents_callee`] decides.
    ///
    /// A group's requirement is its members' common one, as [`Self::call_requirement`] decides
    /// them. Outside an `anyhow` fn, a group whose members differ, or with a member whose mapping
    /// has more than one target, as [`ObligationKind::has_several_targets`] decides, is mixed, and
    /// its bullet takes no `as` clause.
    ///
    /// # Returns
    ///
    /// The groups.
    fn call_groups(
        &self,
        obligations: &[&Obligation],
        calls: &Pairing<usize, usize>,
    ) -> CallGroups {
        let mut labels: Vec<usize> = (0..obligations.len()).collect();
        let mut join = |left: usize, right: usize| {
            let (kept, replaced) = (labels[left], labels[right]);
            for label in &mut labels {
                if *label == replaced {
                    *label = kept;
                }
            }
        };
        for bullet_index in &calls.paired_docs {
            let paired = sorted_facts(calls, *bullet_index);
            for window in paired.windows(2) {
                join(window[0], window[1]);
            }
        }
        let callees: Vec<(usize, &CalleePath)> = obligations
            .iter()
            .enumerate()
            .filter_map(|(obligation_index, obligation)| {
                Some((obligation_index, obligation.kind.callee()?.primary()))
            })
            .collect();
        for (position, (left_index, left)) in callees.iter().enumerate() {
            for (right_index, right) in &callees[position + 1..] {
                if left.suggested() == right.suggested()
                    || self.path_call_documents(left, right)
                    || self.path_call_documents(right, left)
                {
                    join(*left_index, *right_index);
                }
            }
        }
        let mut call_groups = CallGroups::default();
        let mut group_of_label: HashMap<usize, usize> = HashMap::new();
        for (obligation_index, _) in &callees {
            let group_index = *group_of_label
                .entry(labels[*obligation_index])
                .or_insert_with(|| {
                    call_groups.groups.push(CallGroup::default());
                    call_groups.groups.len() - 1
                });
            call_groups.group_of.insert(*obligation_index, group_index);
            call_groups.groups[group_index]
                .members
                .push(*obligation_index);
        }
        for group in &mut call_groups.groups {
            let kinds: Vec<&ObligationKind> = group
                .members
                .iter()
                .map(|member| &obligations[*member].kind)
                .collect();
            let mut requirements = kinds.iter().filter_map(|kind| self.call_requirement(kind));
            let Some(first) = requirements.next() else {
                continue;
            };
            let has_several_targets =
                !self.fn_item.is_anyhow && kinds.iter().any(|kind| kind.has_several_targets());
            if !has_several_targets && requirements.all(|requirement| requirement == first) {
                group.mode = CallGroupMode::Uniform(first);
                continue;
            }
            let mut ways = Vec::new();
            for way in kinds.into_iter().flat_map(ObligationKind::ways) {
                if !ways.contains(&way) {
                    ways.push(way);
                }
            }
            group.mode = CallGroupMode::Mixed { ways };
        }
        call_groups
    }

    /// # Returns
    ///
    /// Whether `path_call` is a call written as a path, and a bullet with its path would document
    /// `other`, as [`Self::documents_callee`] decides.
    fn path_call_documents(&self, path_call: &CalleePath, other: &CalleePath) -> bool {
        path_call.form == CallForm::Path
            && self.documents_callee(
                other,
                &self.resolved_bullet(&path_call.path, path_call.is_rooted),
            )
    }

    /// Pairs callees with bullets' paths with [`pair_by`]: first as [`PathResolver::matches_call`]
    /// matches them, then as [`PathResolver::matches_linked`] matches them with
    /// [`Self::call_qualifier_links`].
    ///
    /// # Returns
    ///
    /// The pairing.
    fn pair_calls(
        &self,
        callees: &[Keyed<usize, ResolvedCallee<'_>>],
        documented: &[Keyed<usize, ResolvedPath<'_>>],
    ) -> Pairing<usize, usize> {
        pair_by(
            callees,
            documented,
            |callee, doc| self.resolver.matches_call(callee, doc),
            |callee, doc| PathResolver::matches_linked(callee, doc, self.call_qualifier_links),
        )
    }

    /// # Returns
    ///
    /// Whether the bullet's path `documented` documents `callee` in either pass of
    /// [`Self::pair_calls`].
    fn documents_callee(&self, callee: &CalleePath, documented: &ResolvedPath<'_>) -> bool {
        let callee = self.resolved_callee(callee);
        self.resolver.matches_call(&callee, documented)
            || PathResolver::matches_linked(&callee, documented, self.call_qualifier_links)
    }

    /// # Type Parameters
    ///
    /// * `'callee` - The lifetime of the callee.
    ///
    /// # Returns
    ///
    /// `callee` with what its path resolves to.
    fn resolved_callee<'callee>(&self, callee: &'callee CalleePath) -> ResolvedCallee<'callee> {
        ResolvedCallee {
            callee,
            target: self.resolver.resolve_callee(callee),
        }
    }

    /// # Type Parameters
    ///
    /// * `'path` - The lifetime of the bullet's path.
    ///
    /// # Returns
    ///
    /// The bullet's path `path`, rooted if `is_rooted` is set, with what it resolves to.
    fn resolved_bullet<'path>(
        &self,
        path: &'path SymbolPath,
        is_rooted: bool,
    ) -> ResolvedPath<'path> {
        ResolvedPath {
            path,
            target: self.resolver.resolve(path, is_rooted),
        }
    }

    /// Decides what the `as` clause of a call bullet must say for an obligation of `kind`, on its
    /// own, before its callee's group decides the bullet's requirement:
    ///
    /// * A `Forward` needs what its mapping needs, as [`Self::mapping_requirement`] describes.
    /// * An `Either` needs the error it maps into, its one target, as [`target_requirement`]
    ///   describes.
    /// * An `EitherUnknown` needs an `as` clause with any one target.
    /// * In an `anyhow` fn, none needs an `as` clause.
    ///
    /// # Returns
    ///
    /// The requirement, or [`None`] for a kind without a callee.
    fn call_requirement(&self, kind: &ObligationKind) -> Option<AsRequirement> {
        match kind {
            ObligationKind::Forward { mapping, .. } => Some(self.mapping_requirement(mapping)),
            ObligationKind::Either { .. } | ObligationKind::EitherUnknown { .. }
                if self.fn_item.is_anyhow =>
            {
                Some(AsRequirement::Absent)
            }
            ObligationKind::Either { errors, .. } => Some(target_requirement(errors)),
            ObligationKind::EitherUnknown { .. } => Some(AsRequirement::Unchecked),
            ObligationKind::Direct { .. }
            | ObligationKind::HelperError { .. }
            | ObligationKind::ReturnedFrom { .. } => None,
        }
    }

    /// # Returns
    ///
    /// What the `as` clause must say for an error mapped by `mapping`: nothing in an `anyhow` fn,
    /// if the error is unchanged or if it is mapped in more than one way, the type of a conversion
    /// or one of its variants, any one target if the scan can't name the type, `anyhow::Error` for
    /// an anyhow context, and the error that an explicit mapping maps into, as
    /// [`target_requirement`] describes.
    fn mapping_requirement(&self, mapping: &Mapping) -> AsRequirement {
        if self.fn_item.is_anyhow {
            return AsRequirement::Absent;
        }
        match mapping {
            Mapping::Into { errors } => target_requirement(errors),
            Mapping::Unchanged | Mapping::Several { .. } => AsRequirement::Absent,
            Mapping::Converted {
                target: Some(target),
            } => AsRequirement::TypeOrVariants {
                error_type: target.clone(),
            },
            Mapping::Converted { target: None } => AsRequirement::Unchecked,
            Mapping::Context => AsRequirement::Target {
                spellings: vec![SymbolPath::anyhow_error()],
            },
        }
    }

    /// # Returns
    ///
    /// Whether a bullet whose `as` clause has `as_targets`, or none if [`None`], documents what it
    /// names: in an `anyhow` fn always, since [`Self::anyhow_as_findings`] reports its `as` clause,
    /// and otherwise if it fits `requirement`, as [`Self::satisfies`] decides.
    fn fits(&self, as_targets: Option<&[SymbolPath]>, requirement: &AsRequirement) -> bool {
        self.fn_item.is_anyhow || self.satisfies(as_targets, requirement)
    }

    /// # Returns
    ///
    /// Whether a bullet whose `as` clause has `as_targets`, or none if [`None`], fits
    /// `requirement`. An `as` clause names one target: the target fits when it matches one of the
    /// required target's spellings, or, for a type, when it names the type or one of its variants.
    /// A type, and a required `anyhow::Error`, is matched only by a path that names the same type,
    /// as [`Self::names_same_type`] decides.
    fn satisfies(&self, as_targets: Option<&[SymbolPath]>, requirement: &AsRequirement) -> bool {
        match (requirement, as_targets) {
            (AsRequirement::Absent, None) | (AsRequirement::Unchecked, Some([_])) => true,
            (AsRequirement::TypeOrVariants { error_type }, Some([documented])) => {
                self.names_type_or_variant(error_type, documented)
            }
            (AsRequirement::Target { spellings }, Some([documented])) => {
                let anyhow_error = SymbolPath::anyhow_error();
                spellings.iter().any(|spelling| {
                    if *spelling == anyhow_error {
                        self.names_same_type(spelling, documented)
                    } else {
                        self.paths_match(spelling, documented)
                    }
                })
            }
            _ => false,
        }
    }

    /// # Returns
    ///
    /// The indices of the direct bullets whose head names `error_type` or one of its variants, or
    /// of every direct bullet if `error_type` is [`None`].
    fn bullets_of_error_type(&self, error_type: Option<&SymbolPath>) -> Vec<usize> {
        let documents = |head: &SymbolPath| {
            error_type.is_none_or(|error_type| self.names_type_or_variant(error_type, head))
        };
        self.section
            .direct_bullets
            .iter()
            .enumerate()
            .filter(|(_, bullet)| documents(&bullet.head))
            .map(|(bullet_index, _)| bullet_index)
            .collect()
    }

    /// # Returns
    ///
    /// Whether `documented` names `error_type` or one of its variants, as [`Self::names_same_type`]
    /// decides.
    fn names_type_or_variant(&self, error_type: &SymbolPath, documented: &SymbolPath) -> bool {
        self.names_same_type(error_type, documented)
            || documented
                .parent()
                .is_some_and(|parent| self.names_same_type(error_type, &parent))
    }

    /// # Returns
    ///
    /// Whether `fact` and `documented` name the same type: by [`FileIndex::names_same_type`], or
    /// because the file's qualifier links link their qualifiers.
    fn names_same_type(&self, fact: &SymbolPath, documented: &SymbolPath) -> bool {
        self.file_index
            .names_same_type(&self.fn_item.scope, fact, documented)
            || self.is_loosely_paired(fact, documented)
    }

    /// Finds a well-formed direct bullet, in either subsection, that names an error that
    /// `obligation` maps its callee's error into, as [`ObligationKind::mapped_errors`] gives them,
    /// and that names no error the body returns directly: the bullet documents the mapped call as a
    /// head. The bullet is recorded in `state` with the call bullet that replaces it, as the
    /// callee's group requires it.
    ///
    /// # Returns
    ///
    /// Whether there is such a bullet.
    fn record_mapped_placement(
        &self,
        obligation_index: usize,
        obligation: &Obligation,
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> bool {
        let Some(callee) = obligation.kind.callee() else {
            return false;
        };
        let Some(bullet_index) = (0..obligation.kind.mapped_errors().len())
            .flat_map(|error_index| {
                sorted_docs(
                    &coverage.mapped,
                    ErrorKey {
                        obligation_index,
                        error_index,
                    },
                )
            })
            .find(|bullet_index| {
                self.section.direct_bullets[*bullet_index].status != BulletStatus::Malformed
                    && !coverage.directs.paired_docs.contains(bullet_index)
            })
        else {
            return false;
        };
        let Some((_, group)) = coverage.groups.group(obligation_index) else {
            return false;
        };
        state.reported_directs.insert(bullet_index);
        let replacement = self.mapped_call(callee.primary(), group.requirement());
        match state
            .mapped_placements
            .iter_mut()
            .find(|placement| placement.bullet_index == bullet_index)
        {
            Some(placement) => placement.mapped_calls.push(replacement),
            None => state.mapped_placements.push(MappedPlacement {
                bullet_index,
                mapped_calls: vec![replacement],
            }),
        }
        true
    }

    /// # Returns
    ///
    /// The finding of a direct bullet that names an error that the body maps the errors of the
    /// calls of `placement` into, at the bullet.
    fn mapped_placement_finding(&self, placement: &MappedPlacement) -> Finding {
        let bullet = &self.section.direct_bullets[placement.bullet_index];
        let callees: Vec<String> = placement
            .mapped_calls
            .iter()
            .map(|mapped_call| format!("`{}`", mapped_call.callee))
            .collect();
        let suggestions: Vec<String> = placement
            .mapped_calls
            .iter()
            .map(|mapped_call| format!("\"{}\"", mapped_call.suggestion))
            .collect();
        let whose_errors = match callees.as_slice() {
            [callee] => format!("{callee}'s errors"),
            _ => format!("the errors of {}", join_words(&callees)),
        };
        let type_hint = if placement
            .mapped_calls
            .iter()
            .any(|mapped_call| mapped_call.has_type_placeholder)
        {
            TYPE_PLACEHOLDER_HINT
        } else {
            ""
        };
        Finding {
            position: bullet.position,
            message: format!(
                "[`{}`] is what `{}` maps {whose_errors} into; replace the bullet with {} under \
                 `{}`{type_hint}",
                bullet.head,
                self.fn_item.name,
                join_words(&suggestions),
                SubsectionKind::ForwardedFromCalls.title()
            ),
        }
    }

    /// Finds a well-formed direct bullet that pairs with no error and whose head names an error
    /// that `mapping` maps the `Direct` error `error` into, such as ``[`Error::TaskJoin`]`` for a
    /// join error mapped with `.map_err(Error::TaskJoin)`: the bullet documents the error by its
    /// target. The bullet is recorded as reported in `state`.
    ///
    /// # Returns
    ///
    /// The finding that tells the bullet to name the error, with the target in its `as` clause, or
    /// [`None`] if there is no such bullet.
    fn mapped_target_finding(
        &self,
        error: &Spellings,
        mapping: &Mapping,
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> Option<Finding> {
        let (Mapping::Into { errors } | Mapping::Several { built: errors, .. }) = mapping else {
            return None;
        };
        let bullet_index = (0..self.section.direct_bullets.len()).find(|bullet_index| {
            let bullet = &self.section.direct_bullets[*bullet_index];
            bullet.status != BulletStatus::Malformed
                && !coverage.directs.paired_docs.contains(bullet_index)
                && !state.reported_directs.contains(bullet_index)
                && errors.iter().any(|target| {
                    target
                        .paths()
                        .iter()
                        .any(|path| self.paths_match(path, &bullet.head))
                })
        })?;
        state.reported_directs.insert(bullet_index);
        let bullet = &self.section.direct_bullets[bullet_index];
        let requirement = self.mapping_requirement(mapping);
        Some(Finding {
            position: bullet.position,
            message: format!(
                "[`{}`] is what `{}` maps [`{}`] into; replace the bullet with \"{}\"{}",
                bullet.head,
                self.fn_item.name,
                error.primary(),
                direct_suggestion(error.primary(), &requirement),
                placeholder_hint(&requirement)
            ),
        })
    }

    /// Reports a mismatch: the first paired bullet that documents no other obligation and has no
    /// finding yet is reported for its `as` clause, which a call bullet must fit as its callee's
    /// group requires it. If there is none, the obligation is missing.
    ///
    /// # Returns
    ///
    /// The finding, or [`None`] if the obligation is missing and its callee's group is already
    /// reported missing, or if the obligation's kind doesn't fit the mismatched bullets: a
    /// `Returned directly` bullet's mismatch of an obligation other than a `Direct`, or a call
    /// bullet's mismatch of an obligation without a callee.
    fn mismatch_finding(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        mismatch: &Mismatch,
        state: &mut CheckState,
    ) -> Option<Finding> {
        let obligation = obligations[mismatch.obligation_index];
        match &mismatch.bullets {
            MismatchedBullets::Direct { bullet_indices } => {
                let ObligationKind::Direct { error, mapping } = &obligation.kind else {
                    return None;
                };
                let Some(bullet_index) = bullet_indices.iter().copied().find(|bullet_index| {
                    !state.documenting_directs.contains(bullet_index)
                        && !state.reported_directs.contains(bullet_index)
                }) else {
                    return Some(self.missing_direct_finding(obligation, error, mapping));
                };
                state.reported_directs.insert(bullet_index);
                let bullet = &self.section.direct_bullets[bullet_index];
                let requirement = self.mapping_requirement(mapping);
                let suggested_head = match (&requirement, error.converted_from()) {
                    (AsRequirement::Absent, Some(_)) => error.primary(),
                    _ => &bullet.head,
                };
                Some(Finding {
                    position: bullet.position,
                    message: format!(
                        "{}, but its bullet {}; write \"{}\"{}",
                        self.describe_direct(error, mapping, &requirement, true),
                        describe_mismatched_as_clause(bullet.as_targets.as_deref(), &requirement),
                        direct_suggestion(suggested_head, &requirement),
                        placeholder_hint(&requirement)
                    ),
                })
            }
            MismatchedBullets::Call { bullet_indices } => {
                let Some(bullet_index) = bullet_indices.iter().copied().find(|bullet_index| {
                    !state.documenting_calls.contains(bullet_index)
                        && !state.reported_calls.contains(bullet_index)
                }) else {
                    return self.missing_call_finding(
                        mismatch.obligation_index,
                        obligation,
                        coverage,
                        state,
                    );
                };
                let (_, group) = coverage.groups.group(mismatch.obligation_index)?;
                state.reported_calls.insert(bullet_index);
                let bullet = &self.section.call_bullets[bullet_index];
                let callee = bullet.callee.to_string();
                let description = match &group.mode {
                    CallGroupMode::Uniform(_) => {
                        self.describe_call(&obligation.kind, &callee, true)
                    }
                    CallGroupMode::Mixed { ways } => format!(
                        "{}, which takes no `as` clause",
                        self.describe_mixed(ways, &callee)
                    ),
                };
                Some(Finding {
                    position: bullet.position,
                    message: format!(
                        "{description}, but its bullet {}; write \"{}\"{}",
                        describe_mismatched_as_clause(
                            bullet.as_targets.as_deref(),
                            group.requirement()
                        ),
                        self.call_suggestion(&callee, group.requirement()),
                        placeholder_hint(group.requirement())
                    ),
                })
            }
        }
    }

    /// # Returns
    ///
    /// The finding of each duplicate call bullet of `coverage`, which asks for its removal and, if
    /// the first bullet for its callee pairs with an obligation, names the bullet that documents
    /// the callee, as the callee's group requires it.
    fn duplicate_call_findings(&self, coverage: &Coverage) -> Vec<Finding> {
        coverage
            .duplicate_calls
            .iter()
            .map(|duplicate_call| {
                let duplicate = &self.section.call_bullets[duplicate_call.duplicate];
                let first = &self.section.call_bullets[duplicate_call.first];
                let advice = sorted_facts(&coverage.calls, duplicate_call.first)
                    .first()
                    .and_then(|obligation_index| coverage.groups.group(*obligation_index))
                    .map_or_default(|(_, group)| {
                        format!(
                            ", and document its errors with \"* {}'s errors{}.\"{}",
                            first.reference(),
                            as_clause_text(group.requirement()),
                            placeholder_hint(group.requirement())
                        )
                    });
                Finding {
                    position: duplicate.position,
                    message: format!(
                        "\"{}\" is another bullet for {}, which takes one bullet; remove \
                         it{advice}",
                        duplicate.quoted(),
                        first.reference()
                    ),
                }
            })
            .collect()
    }

    /// Reports the well-formed bullets with an `as` clause of an `anyhow` fn, whose bullets take
    /// none, unless `state` records them as reported.
    ///
    /// # Returns
    ///
    /// A finding for each such bullet, or none outside an `anyhow` fn.
    fn anyhow_as_findings(&self, state: &CheckState) -> Vec<Finding> {
        if !self.fn_item.is_anyhow {
            return Vec::new();
        }
        let fn_name = &self.fn_item.name;
        let directs = self
            .section
            .direct_bullets
            .iter()
            .enumerate()
            .filter(|(bullet_index, bullet)| {
                bullet.status == BulletStatus::Placed
                    && bullet.as_targets.is_some()
                    && !state.reported_directs.contains(bullet_index)
            })
            .map(|(_, bullet)| anyhow_as_finding(fn_name, bullet));
        let calls = self
            .section
            .call_bullets
            .iter()
            .enumerate()
            .filter(|(bullet_index, bullet)| {
                bullet.status == BulletStatus::Placed
                    && bullet.as_targets.is_some()
                    && !state.reported_calls.contains(bullet_index)
            })
            .map(|(_, bullet)| Finding {
                position: bullet.position,
                message: anyhow_as_message(
                    fn_name,
                    &bullet.quoted(),
                    &format!("* {}'s errors.", bullet.reference()),
                ),
            });
        directs.chain(calls).collect()
    }

    /// Finds the well-formed bullets that are paired with obligations but document none of them,
    /// since their `as` clause fits none: a direct bullet paired with `Direct` errors, and a call
    /// bullet paired with callees. Bullets with a finding are skipped, and each reported bullet is
    /// recorded as reported in `state`.
    ///
    /// # Returns
    ///
    /// A finding for each such bullet, which describes how the body maps what the bullet names.
    fn extra_bullet_findings(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> Vec<Finding> {
        let mut findings = Vec::new();
        for (bullet_index, bullet) in self.section.direct_bullets.iter().enumerate() {
            if bullet.status != BulletStatus::Placed
                || state.documenting_directs.contains(&bullet_index)
                || state.reported_directs.contains(&bullet_index)
            {
                continue;
            }
            let mut paired: Vec<ErrorKey> = coverage
                .directs
                .pairs
                .iter()
                .filter(|(_, doc_key)| *doc_key == bullet_index)
                .map(|(error_key, _)| *error_key)
                .collect();
            paired.sort_unstable_by_key(|error_key| error_key.obligation_index);
            let descriptions: Vec<String> = paired
                .iter()
                .filter_map(
                    |error_key| match &obligations[error_key.obligation_index].kind {
                        ObligationKind::Direct { error, mapping } => Some(self.describe_direct(
                            error,
                            mapping,
                            &self.mapping_requirement(mapping),
                            true,
                        )),
                        _ => None,
                    },
                )
                .collect();
            if descriptions.is_empty() {
                continue;
            }
            state.reported_directs.insert(bullet_index);
            findings.push(Finding {
                position: bullet.position,
                message: format!(
                    "\"{}\" documents nothing: {}; remove the bullet",
                    bullet.quoted(),
                    descriptions.join(", and ")
                ),
            });
        }
        for (bullet_index, bullet) in self.section.call_bullets.iter().enumerate() {
            if bullet.status != BulletStatus::Placed
                || state.documenting_calls.contains(&bullet_index)
                || state.reported_calls.contains(&bullet_index)
            {
                continue;
            }
            let paired = sorted_facts(&coverage.calls, bullet_index);
            let descriptions: Vec<String> = paired
                .iter()
                .map(|obligation_index| {
                    self.describe_call(
                        &obligations[*obligation_index].kind,
                        &bullet.callee.to_string(),
                        true,
                    )
                })
                .collect();
            if descriptions.is_empty() {
                continue;
            }
            state.reported_calls.insert(bullet_index);
            findings.push(Finding {
                position: bullet.position,
                message: format!(
                    "\"{}\" documents nothing: {}; remove the bullet",
                    bullet.quoted(),
                    descriptions.join(", and ")
                ),
            });
        }
        findings
    }

    /// Finds the well-formed bullets that document nothing the body does:
    ///
    /// * A direct bullet whose head names a function that the body forwards, which documents a call
    ///   in the wrong subsection.
    /// * A direct bullet that pairs with no error and doesn't name the fn's own error type, as
    ///   [`Self::names_own_error_type`] decides: if its head is an error that the body maps a
    ///   call's error into, the call's bullet documents it; otherwise, it is stale, unless the body
    ///   writes what it names somewhere that may be an error of the fn, as [`Self::head_mention`]
    ///   decides. If the body writes it only as data of errors that the fn builds, the finding
    ///   names the error whose head it is.
    /// * A call bullet that pairs with no callee and whose callee [`Self::is_stale_forward`] finds
    ///   stale. A bullet that names a `let` closure is told so.
    ///
    /// Each reported bullet is recorded as reported in `state`.
    ///
    /// # Returns
    ///
    /// A finding for each such bullet.
    fn stale_findings(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> Vec<Finding> {
        let fn_name = &self.fn_item.name;
        let mut findings = Vec::new();
        for (bullet_index, bullet) in self.section.direct_bullets.iter().enumerate() {
            if bullet.status != BulletStatus::Placed
                || state.paired_directs.contains(&bullet_index)
                || state.reported_directs.contains(&bullet_index)
            {
                continue;
            }
            if coverage.callee_heads.paired_docs.contains(&bullet_index) {
                state.reported_directs.insert(bullet_index);
                findings.push(self.callee_head_finding(bullet));
                continue;
            }
            if self.names_own_error_type(bullet) {
                continue;
            }
            if let Some(mapped_call) = self.mapped_call_of(obligations, coverage, bullet_index) {
                state.reported_directs.insert(bullet_index);
                findings.push(self.mapped_head_finding(bullet, &mapped_call));
                continue;
            }
            match self.head_mention(obligations, &bullet.head) {
                HeadMention::MayBeError => continue,
                HeadMention::ErrorData(error_head) => {
                    state.reported_directs.insert(bullet_index);
                    findings.push(Finding {
                        position: bullet.position,
                        message: format!(
                            "[`{}`] names data of [`{error_head}`], which is the head of the \
                             error that `{fn_name}` builds; remove the bullet",
                            bullet.head
                        ),
                    });
                    continue;
                }
                HeadMention::Unmentioned => {}
            }
            state.reported_directs.insert(bullet_index);
            let advice = if self.facts.has_own_depth_opaque_site() {
                format!(
                    "remove the bullet, document the call that returns it under `{}`, or, if a \
                     value that `{fn_name}` forwards carries it, move the bullet under `{}`",
                    SubsectionKind::ForwardedFromCalls.title(),
                    SubsectionKind::ForwardedFromValues.title()
                )
            } else {
                format!(
                    "remove the bullet, or document the call that returns it under `{}`",
                    SubsectionKind::ForwardedFromCalls.title()
                )
            };
            findings.push(Finding {
                position: bullet.position,
                message: format!(
                    "[`{}`] is documented under `{}`, but `{fn_name}` never returns it directly; \
                     {advice}",
                    bullet.head,
                    SubsectionKind::ReturnedDirectly.title()
                ),
            });
        }
        for (bullet_index, bullet) in self.section.call_bullets.iter().enumerate() {
            if bullet.status != BulletStatus::Placed
                || coverage.calls.paired_docs.contains(&bullet_index)
                || state.reported_calls.contains(&bullet_index)
                || !self.is_stale_forward(bullet)
            {
                continue;
            }
            let message = if self.names_closure(&bullet.callee) {
                self.closure_bullet_message(bullet)
            } else if self.facts.has_own_depth_opaque_site() {
                format!(
                    "\"{}'s errors\" names a function whose errors `{fn_name}` never forwards \
                     from a call; remove the bullet, or, if a value that `{fn_name}` forwards \
                     carries them, move the bullet under `{}`{}",
                    bullet.reference(),
                    SubsectionKind::ForwardedFromValues.title(),
                    self.spelling_hint(obligations, coverage, bullet)
                )
            } else {
                format!(
                    "\"{}'s errors\" names a function whose errors `{fn_name}` never forwards{}",
                    bullet.reference(),
                    self.spelling_hint(obligations, coverage, bullet)
                )
            };
            state.reported_calls.insert(bullet_index);
            findings.push(Finding {
                position: bullet.position,
                message,
            });
        }
        findings
    }

    /// # Returns
    ///
    /// The finding of the direct bullet at `bullet_index`, which is under `Forwarded from calls`:
    /// if it pairs with no error, a head that names a function the body forwards, or an error that
    /// the body maps a call's error into, documents the call, whose bullet documents it, so it is
    /// reported for removal. Otherwise it is told to move to `Returned directly`.
    fn misplaced_direct_finding(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        bullet_index: usize,
    ) -> Finding {
        let bullet = &self.section.direct_bullets[bullet_index];
        if !coverage.directs.paired_docs.contains(&bullet_index) {
            if coverage.callee_heads.paired_docs.contains(&bullet_index) {
                return self.callee_head_finding(bullet);
            }
            if let Some(mapped_call) = self.mapped_call_of(obligations, coverage, bullet_index) {
                return self.mapped_head_finding(bullet, &mapped_call);
            }
        }
        Finding {
            position: bullet.position,
            message: format!(
                "[`{}`] documents an error rather than a forwarded call; move it to `{}`",
                bullet.head,
                SubsectionKind::ReturnedDirectly.title()
            ),
        }
    }

    /// # Returns
    ///
    /// The finding of `bullet`, whose head names a function whose errors the body forwards and
    /// whose call bullet documents them, at the bullet.
    fn callee_head_finding(&self, bullet: &DirectBullet) -> Finding {
        Finding {
            position: bullet.position,
            message: format!(
                "[`{}`] names a function rather than an error, and `{}` documents the errors that \
                 `{}` forwards from it; remove the bullet",
                bullet.head,
                SubsectionKind::ForwardedFromCalls.title(),
                self.fn_item.name
            ),
        }
    }

    /// # Returns
    ///
    /// The finding of `bullet`, whose head names an error that the body maps the errors of
    /// `mapped_call` into, which its call bullet documents, at the bullet.
    fn mapped_head_finding(&self, bullet: &DirectBullet, mapped_call: &MappedCall) -> Finding {
        let type_hint = if mapped_call.has_type_placeholder {
            TYPE_PLACEHOLDER_HINT
        } else {
            ""
        };
        Finding {
            position: bullet.position,
            message: format!(
                "[`{}`] is what `{}` maps `{}`'s errors into, which \"{}\" documents under `{}`; \
                 remove the bullet{type_hint}",
                bullet.head,
                self.fn_item.name,
                mapped_call.callee,
                mapped_call.suggestion,
                SubsectionKind::ForwardedFromCalls.title()
            ),
        }
    }

    /// # Returns
    ///
    /// The first call, in obligation order, whose error an `Either` maps into an error that the
    /// head of the direct bullet at `bullet_index` names, with the call bullet that documents it as
    /// written, or as suggested if no call bullet pairs with the call, or [`None`] if there is no
    /// such call.
    fn mapped_call_of(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        bullet_index: usize,
    ) -> Option<MappedCall> {
        let obligation_index = coverage
            .mapped
            .pairs
            .iter()
            .filter(|(_, doc_key)| *doc_key == bullet_index)
            .map(|(error_key, _)| error_key.obligation_index)
            .min()?;
        let callee = obligations[obligation_index].kind.callee()?.primary();
        let (_, group) = coverage.groups.group(obligation_index)?;
        let Some(call_bullet_index) = sorted_docs(&coverage.calls, obligation_index)
            .first()
            .copied()
        else {
            return Some(self.mapped_call(callee, group.requirement()));
        };
        Some(MappedCall {
            callee: callee.display(),
            suggestion: format!(
                "* {}.",
                self.section.call_bullets[call_bullet_index].quoted()
            ),
            has_type_placeholder: false,
        })
    }

    /// # Returns
    ///
    /// The call to `callee`, whose bullet must fit `requirement`, with the bullet that documents
    /// it.
    fn mapped_call(&self, callee: &CalleePath, requirement: &AsRequirement) -> MappedCall {
        MappedCall {
            callee: callee.display(),
            suggestion: self.call_suggestion(&callee.suggested(), requirement),
            has_type_placeholder: callee.form == CallForm::Method,
        }
    }

    /// Finds a well-formed direct bullet, in either subsection, whose head names the callee of the
    /// obligation at `obligation_index`, a call without a call bullet, and pairs with no error: the
    /// bullet documents the call as a head. A finding at the bullet, which suggests the bullet that
    /// the callee's group requires, is recorded in `state`, unless it has one.
    ///
    /// # Returns
    ///
    /// Whether there is such a bullet.
    fn record_callee_placement(
        &self,
        obligation_index: usize,
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> bool {
        let Some(bullet_index) = sorted_docs(&coverage.callee_heads, obligation_index)
            .into_iter()
            .find(|bullet_index| {
                self.section.direct_bullets[*bullet_index].status != BulletStatus::Malformed
                    && !coverage.directs.paired_docs.contains(bullet_index)
            })
        else {
            return false;
        };
        let Some((_, group)) = coverage.groups.group(obligation_index) else {
            return false;
        };
        if state.reported_directs.insert(bullet_index) {
            let bullet = &self.section.direct_bullets[bullet_index];
            state.findings.push(Finding {
                position: bullet.position,
                message: format!(
                    "[`{}`] names a function whose errors `{}` forwards rather than an error; \
                     replace the bullet with \"{}\" under `{}`",
                    bullet.head,
                    self.fn_item.name,
                    self.call_suggestion(&bullet.head.to_string(), group.requirement()),
                    SubsectionKind::ForwardedFromCalls.title()
                ),
            });
        }
        true
    }

    /// # Returns
    ///
    /// Whether `callee` is one segment that the body binds a closure to with `let`.
    fn names_closure(&self, callee: &SymbolPath) -> bool {
        callee.len() == 1 && self.facts.closure_names.contains(callee.last())
    }

    /// # Returns
    ///
    /// The finding message of a call bullet that names a `let` closure of the body.
    fn closure_bullet_message(&self, bullet: &CallBullet) -> String {
        format!(
            "\"{}'s errors\" names a closure, which is never a callee; document the calls whose \
             errors `{}` returns, which `{}` forwards",
            bullet.reference(),
            bullet.callee,
            self.fn_item.name
        )
    }

    /// Finds where the body writes the path that `documented` names, matched as a mention.
    ///
    /// A path written as data of a constructor, as [`BodyFacts::data_mentions`] holds it, is no
    /// error of the fn when one of the constructors around it is an error that the fn builds for
    /// one of `obligations`, as [`ObligationKind::built_errors`] lists them: the error is the
    /// constructor's value, and the path is part of it. A path written anywhere else may still be
    /// an error of the fn, such as an `Err` that the body assigns and returns later, a `break`
    /// value, or an error that the body hands to a call, a carrier or a macro, or builds in a
    /// closure.
    ///
    /// # Type Parameters
    ///
    /// * `'check` - The lifetime of the check and of the obligations.
    ///
    /// # Returns
    ///
    /// * [`HeadMention::MayBeError`] if some matching path may be an error of the fn.
    /// * [`HeadMention::ErrorData`] if every matching path is data of an error that the fn builds,
    ///   with the head of the first error, in obligation order, whose spellings hold the outermost
    ///   such constructor of the first matching path. An error that a constructor fn `Type::ctor`
    ///   whose body the scan can't read builds, a `ReturnedFrom`, is headed by `Type`.
    /// * [`HeadMention::Unmentioned`] if no path matches.
    fn head_mention<'check>(
        &'check self,
        obligations: &[&'check Obligation],
        documented: &SymbolPath,
    ) -> HeadMention<'check> {
        let scope = &self.fn_item.scope;
        if self
            .facts
            .mentions
            .iter()
            .any(|mention| scope.matches_mention(documented, mention))
        {
            return HeadMention::MayBeError;
        }
        let built_errors: Vec<&Spellings> = obligations
            .iter()
            .flat_map(|obligation| obligation.kind.built_errors())
            .collect();
        let built_error_of = |constructor: &'check SymbolPath| {
            let built_error = built_errors
                .iter()
                .copied()
                .find(|error| error.paths().contains(constructor))
                .map(Spellings::primary);
            built_error.or_else(|| {
                obligations
                    .iter()
                    .any(|obligation| match &obligation.kind {
                        ObligationKind::ReturnedFrom { builder, .. } => {
                            builder.form == CallForm::Path
                                && builder.path.parent().as_ref() == Some(constructor)
                        }
                        _ => false,
                    })
                    .then_some(constructor)
            })
        };
        let mut first_error = None;
        for data_mention in &self.facts.data_mentions {
            if !scope.matches_mention(documented, &data_mention.path) {
                continue;
            }
            let Some(error) = data_mention.constructors.iter().find_map(built_error_of) else {
                return HeadMention::MayBeError;
            };
            first_error.get_or_insert(error);
        }
        first_error.map_or(HeadMention::Unmentioned, HeadMention::ErrorData)
    }

    /// # Returns
    ///
    /// Whether the head of `bullet` names the fn's own error type, which the signature guarantees,
    /// so the bullet is never stale.
    fn names_own_error_type(&self, bullet: &DirectBullet) -> bool {
        self.fn_item
            .own_error_type
            .as_ref()
            .is_some_and(|own_error_type| {
                self.fn_item
                    .scope
                    .matches_exactly(&bullet.head, own_error_type)
            })
    }

    /// Decides whether a call bullet's callee that no obligation names is stale.
    ///
    /// The callee is kept if it matches a nested callee: a callee whose error leaves a closure or
    /// an async block of the body, such as a `?` inside an async block that the body hands to a
    /// helper, the callee of a possibly recursive call of a trait impl method, or a callable
    /// parameter of the fn that the body hands to a spawn fn by name.
    ///
    /// A callee that the body only mentions, such as a call whose `Option` it checks or a callable
    /// parameter that it passes to another call, is stale, even beside an opaque site, whose errors
    /// are documented under `Forwarded from values`.
    ///
    /// # Returns
    ///
    /// Whether the callee of `bullet` is stale.
    fn is_stale_forward(&self, bullet: &CallBullet) -> bool {
        let documented = self.resolved_bullet(&bullet.callee, bullet.is_rooted);
        !self
            .facts
            .nested_callees
            .iter()
            .any(|nested_callee| self.documents_callee(nested_callee, &documented))
    }

    /// Finds the spellings that the stale call bullet `bullet` may mean: those of the callees whose
    /// last segment is the bullet's and that no call bullet documents, the callees of the
    /// obligations first, in position order, then the nested callees, in the order of their
    /// spellings, each spelling once.
    ///
    /// # Returns
    ///
    /// The hint that suggests the spellings, or nothing if there are none.
    fn spelling_hint(
        &self,
        obligations: &[&Obligation],
        coverage: &Coverage,
        bullet: &CallBullet,
    ) -> String {
        let name = bullet.callee.last();
        let paired: HashSet<usize> = coverage.calls.pairs.iter().map(|(fact, _)| *fact).collect();
        let mut obligation_indices: Vec<usize> = (0..obligations.len())
            .filter(|obligation_index| {
                !paired.contains(obligation_index)
                    && obligations[*obligation_index]
                        .kind
                        .callee()
                        .is_some_and(|callee| callee.primary().path.last() == name)
            })
            .collect();
        obligation_indices.sort_by_key(|obligation_index| obligations[*obligation_index].position);
        let mut nested_callees: Vec<&CalleePath> = self
            .facts
            .nested_callees
            .iter()
            .filter(|nested_callee| {
                nested_callee.path.last() == name
                    && !self.section.call_bullets.iter().any(|call_bullet| {
                        let documented =
                            self.resolved_bullet(&call_bullet.callee, call_bullet.is_rooted);
                        self.documents_callee(nested_callee, &documented)
                    })
            })
            .collect();
        nested_callees.sort_by_key(|nested_callee| nested_callee.suggested());
        let candidates = obligation_indices
            .iter()
            .filter_map(|obligation_index| obligations[*obligation_index].kind.callee())
            .map(CalleeSpellings::primary)
            .chain(nested_callees);
        let mut suggestions: Vec<String> = Vec::new();
        let mut has_type_placeholder = false;
        for candidate in candidates {
            let suggestion = format!("[`{}`]", candidate.suggested());
            if !suggestions.contains(&suggestion) {
                has_type_placeholder |= candidate.form == CallForm::Method;
                suggestions.push(suggestion);
            }
        }
        if suggestions.is_empty() {
            return String::new();
        }
        let type_hint = if has_type_placeholder {
            TYPE_PLACEHOLDER_HINT
        } else {
            ""
        };
        format!(
            "; if it documents a call that `{}` spells differently, write {}{type_hint}",
            self.fn_item.name,
            suggestions.join(" or ")
        )
    }

    /// # Returns
    ///
    /// Whether `fact` and `documented` match: exactly, loosely as [`Self::is_loosely_paired`]
    /// decides, or as `Self` and a name of `Self`.
    fn paths_match(&self, fact: &SymbolPath, documented: &SymbolPath) -> bool {
        let names_self =
            |path: &SymbolPath| path.len() == 1 && self.fn_item.scope.is_self_name(path.last());
        self.fn_item.scope.matches_exactly(fact, documented)
            || self.is_loosely_paired(fact, documented)
            || (names_self(fact) && names_self(documented))
    }

    /// # Returns
    ///
    /// Whether `fact` and `documented` match loosely: their last segments are equal, both are
    /// qualified, and the file's qualifier links link their qualifiers.
    fn is_loosely_paired(&self, fact: &SymbolPath, documented: &SymbolPath) -> bool {
        fact.last() == documented.last()
            && fact.qualifier().zip(documented.qualifier()).is_some_and(
                |(fact_qualifier, doc_qualifier)| {
                    self.qualifier_links
                        .are_linked(fact_qualifier, doc_qualifier)
                },
            )
    }

    /// # Returns
    ///
    /// The finding of a `Direct` error that no direct bullet documents, at the obligation.
    fn missing_direct_finding(
        &self,
        obligation: &Obligation,
        error: &Spellings,
        mapping: &Mapping,
    ) -> Finding {
        let requirement = self.mapping_requirement(mapping);
        Finding {
            position: obligation.position,
            message: format!(
                "{}, but `{}` has no bullet for it; add \"{}\"{}",
                self.describe_direct(error, mapping, &requirement, false),
                SubsectionKind::ReturnedDirectly.title(),
                direct_suggestion(error.primary(), &requirement),
                placeholder_hint(&requirement)
            ),
        }
    }

    /// # Returns
    ///
    /// The finding of a `HelperError` that no direct bullet documents, at the obligation, or
    /// [`None`] for an obligation of another kind.
    fn missing_helper_finding(&self, obligation: &Obligation) -> Option<Finding> {
        let ObligationKind::HelperError { helper, error_type } = &obligation.kind else {
            return None;
        };
        let fn_name = &self.fn_item.name;
        let helper = helper.primary();
        let type_suggestion = error_type
            .as_ref()
            .map_or_default(|error_type| format!(", or \"* [`{error_type}`] if ...\""));
        let built = error_type.as_ref().map_or_else(
            || "an error".to_owned(),
            |error_type| format!("the [`{error_type}`]"),
        );
        Some(Finding {
            position: obligation.position,
            message: format!(
                "`{fn_name}` returns {built} that `{helper}` builds, but `{}` has no bullet for \
                 it; add a bullet for the variant `{helper}` builds{type_suggestion}",
                SubsectionKind::ReturnedDirectly.title()
            ),
        })
    }

    /// # Returns
    ///
    /// The finding of the call obligation at `obligation_index`, which no call bullet documents, at
    /// the obligation, with the bullet that its callee's group requires, or [`None`] for an
    /// obligation without a callee, or if the group is already reported missing, as it is then
    /// recorded in `state`. The finding of a call that is the value of a closure, whose return type
    /// the scan can't resolve, as [`Obligation::is_unresolved_closure_value`] tells, offers to
    /// declare the closure's return type instead.
    fn missing_call_finding(
        &self,
        obligation_index: usize,
        obligation: &Obligation,
        coverage: &Coverage,
        state: &mut CheckState,
    ) -> Option<Finding> {
        let callee = obligation.kind.callee()?.primary();
        let (group_index, group) = coverage.groups.group(obligation_index)?;
        if !state.missing_groups.insert(group_index) {
            return None;
        }
        let requirement = group.requirement();
        let suggestion = self.call_suggestion(&callee.suggested(), requirement);
        let type_hint = if callee.form == CallForm::Method {
            TYPE_PLACEHOLDER_HINT
        } else {
            ""
        };
        if obligation.is_unresolved_closure_value {
            return Some(Finding {
                position: obligation.position,
                message: format!(
                    "can't tell whether `{}` can fail: add \"{suggestion}\"{type_hint}{} if it \
                     can, or declare the closure's return type, as in `|..| -> T {{ .. }}`, if it \
                     can't",
                    callee.display(),
                    placeholder_hint(requirement)
                ),
            });
        }
        let description = match &group.mode {
            CallGroupMode::Uniform(_) => {
                self.describe_call(&obligation.kind, &callee.display(), false)
            }
            CallGroupMode::Mixed { ways } => self.describe_mixed(ways, &callee.display()),
        };
        Some(Finding {
            position: obligation.position,
            message: format!(
                "{description}, but `{}` has no bullet for it; add \"{suggestion}\"{type_hint}{}",
                SubsectionKind::ForwardedFromCalls.title(),
                placeholder_hint(requirement)
            ),
        })
    }

    /// # Returns
    ///
    /// The description of the `Direct` error `error`, mapped by `mapping`, whose bullet must fit
    /// `requirement`, for messages. Outside an `anyhow` fn, an error mapped in more than one way
    /// lists the ways, as [`Mapping::ways`] words them. If `is_mismatch` is set outside an `anyhow`
    /// fn, such an error says that it takes no `as` clause, an error without a conversion says so,
    /// and so does an error that a `From` conversion of the file respelled, with the error it was
    /// converted from.
    fn describe_direct(
        &self,
        error: &Spellings,
        mapping: &Mapping,
        requirement: &AsRequirement,
        is_mismatch: bool,
    ) -> String {
        format!(
            "`{}` returns [`{}`] directly{}",
            self.fn_item.name,
            error.primary(),
            self.describe_mapping(error.converted_from(), mapping, requirement, is_mismatch)
        )
    }

    /// # Returns
    ///
    /// How an error that the fn returns directly is mapped by `mapping`, whose bullet must fit
    /// `requirement`, for the end of a description, such as ``", converted into [`E`]"``, or
    /// nothing if it is unchanged, as [`Self::describe_direct`] describes it. `converted_from` is
    /// the error that a `From` conversion of the file respelled, if one did.
    fn describe_mapping(
        &self,
        converted_from: Option<&SymbolPath>,
        mapping: &Mapping,
        requirement: &AsRequirement,
        is_mismatch: bool,
    ) -> String {
        match (requirement, mapping) {
            (_, Mapping::Several { .. }) if !self.fn_item.is_anyhow => {
                let takes_no_as = if is_mismatch {
                    ", which takes no `as` clause"
                } else {
                    ""
                };
                format!(
                    ", mapped in more than one way ({}){takes_no_as}",
                    join_words(&mapping.ways())
                )
            }
            (AsRequirement::Absent, _) if is_mismatch && !self.fn_item.is_anyhow => converted_from
                .map_or_else(
                    || " without converting it".to_owned(),
                    |converted_from| {
                        format!(
                            ", converted from [`{converted_from}`] by a `From` conversion of this \
                             file, which needs no `as`"
                        )
                    },
                ),
            (AsRequirement::Absent, _) => String::new(),
            (_, Mapping::Into { errors }) => {
                format!(
                    ", mapped into {}",
                    join_links(&mapped_primaries(errors), " or ")
                )
            }
            (
                _,
                Mapping::Converted {
                    target: Some(target),
                },
            ) => format!(", converted into [`{target}`]"),
            _ => ", converted into an error type that `errors-doc` can't name".to_owned(),
        }
    }

    /// # Returns
    ///
    /// The description of how the call obligation of `kind` maps its callee's error, with the
    /// callee spelled as `callee`, for messages. If `is_mismatch` is set, a forward without an
    /// explicit mapping says so. A mapping in more than one way lists the ways, as
    /// [`Self::describe_mixed`] does.
    fn describe_call(&self, kind: &ObligationKind, callee: &str, is_mismatch: bool) -> String {
        let fn_name = &self.fn_item.name;
        let mapping = match kind {
            ObligationKind::Forward { mapping, .. } => mapping,
            ObligationKind::Either { errors, .. } => {
                return format!(
                    "`{fn_name}` maps errors from `{callee}` into {}",
                    join_links(&mapped_primaries(errors), " or ")
                );
            }
            ObligationKind::EitherUnknown { mapper, .. } => {
                return format!(
                    "`{fn_name}` maps errors from `{callee}` with {mapper}, which `errors-doc` \
                     can't resolve"
                );
            }
            ObligationKind::Direct { .. }
            | ObligationKind::HelperError { .. }
            | ObligationKind::ReturnedFrom { .. } => {
                return format!("`{fn_name}` returns errors directly");
            }
        };
        match mapping {
            Mapping::Unchanged if is_mismatch => {
                format!(
                    "`{fn_name}` forwards errors from `{callee}` without mapping them explicitly"
                )
            }
            Mapping::Context if !self.fn_item.is_anyhow => format!(
                "`{fn_name}` wraps errors from `{callee}` in an [`{}`]",
                SymbolPath::anyhow_error()
            ),
            Mapping::Unchanged | Mapping::Context => {
                format!("`{fn_name}` forwards errors from `{callee}`")
            }
            Mapping::Converted {
                target: Some(target),
            } => format!("`{fn_name}` converts errors from `{callee}` into [`{target}`]"),
            Mapping::Converted { target: None } => format!(
                "`{fn_name}` converts errors from `{callee}` into an error type that `errors-doc` \
                 can't name"
            ),
            Mapping::Into { errors } => format!(
                "`{fn_name}` maps errors from `{callee}` into {}",
                join_links(&mapped_primaries(errors), " or ")
            ),
            Mapping::Several { .. } => self.describe_mixed(&mapping.ways(), callee),
        }
    }

    /// # Returns
    ///
    /// The description of the errors of `callee`, which leave the fn in each of `ways`, for
    /// messages, such as ``"`f` forwards errors from `load` in more than one way (unmapped and
    /// mapped into [`Error::Io`])"``.
    fn describe_mixed(&self, ways: &[String], callee: &str) -> String {
        format!(
            "`{}` forwards errors from `{callee}` in more than one way ({})",
            self.fn_item.name,
            join_words(ways)
        )
    }

    /// # Returns
    ///
    /// The bullet that documents a call to `callee`, as a bullet spells it, with an `as` clause
    /// that fits `requirement`, such as ``* [`load`]'s errors, as [`Error::Load`].``. A callable
    /// parameter is a code span.
    fn call_suggestion(&self, callee: &str, requirement: &AsRequirement) -> String {
        let is_callable_param = self
            .fn_item
            .callable_params
            .iter()
            .any(|param| param == callee);
        let reference = if is_callable_param {
            format!("`{callee}`")
        } else {
            format!("[`{callee}`]")
        };
        format!("* {reference}'s errors{}.", as_clause_text(requirement))
    }

    /// # Returns
    ///
    /// The heading of the subsection of `kind`, one level below the section's header, such as
    /// `## Returned directly`.
    fn heading(&self, kind: SubsectionKind) -> String {
        kind.heading(self.section.level)
    }
}

/// Where the body writes the path that a `Returned directly` head names, as
/// [`FnCheck::head_mention`] finds it.
///
/// # Type Parameters
///
/// * `'check` - The lifetime of the obligations and the facts that hold the head.
enum HeadMention<'check> {
    /// Somewhere its value may be an error of the fn.
    MayBeError,

    /// Only as data of errors that the fn builds, with the head of the first of those errors.
    ErrorData(&'check SymbolPath),

    /// Nowhere.
    Unmentioned,
}

/// What the check of the builder bullets has found out about them so far, by bullet index, as
/// [`FnCheck::check_builders`] records it.
#[derive(Default)]
struct BuilderCheck {
    /// The builder bullets that name the builder of an obligation.
    named: HashSet<usize>,

    /// The builder bullets that document an obligation.
    used: HashSet<usize>,

    /// The builder bullets that have a finding.
    reported: HashSet<usize>,

    /// The direct bullets that document an obligation in the old form, without a `returned from`
    /// clause.
    adopted_directs: HashSet<usize>,
}

/// An error that a `ReturnedFrom` obligation returns, with its builder.
///
/// # Type Parameters
///
/// * `'check` - The lifetime of the obligation.
struct BuiltError<'check> {
    builder: &'check CalleePath,
    error_type: Option<&'check SymbolPath>,
    mapping: &'check Mapping,
    position: Position,
}

/// What the `as` clause of a bullet must say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum AsRequirement {
    /// The bullet has no `as` clause.
    #[default]
    Absent,

    /// The bullet's `as` clause names one target by one of its `spellings`.
    Target { spellings: Vec<SymbolPath> },

    /// The bullet's `as` clause names `error_type` or one of its variants, which an explicit
    /// conversion into the type may build.
    TypeOrVariants { error_type: SymbolPath },

    /// The bullet's `as` clause names one target, which isn't checked.
    Unchecked,
}

/// What the check of one fn has found out about its bullets so far.
#[derive(Default)]
struct CheckState {
    /// The direct bullets paired with an error the body returns directly.
    paired_directs: HashSet<usize>,

    /// The direct bullets that document an obligation.
    documenting_directs: HashSet<usize>,

    /// The direct bullets that have a finding.
    reported_directs: HashSet<usize>,

    /// The obligations of the `Direct` errors that a bullet names only in its `as` clause, which
    /// has a finding that asks for the error as its head.
    respelled_directs: HashSet<usize>,

    /// The call bullets that document an obligation.
    documenting_calls: HashSet<usize>,

    /// The call bullets that have a finding.
    reported_calls: HashSet<usize>,

    /// The paired bullets whose `as` clause doesn't fit their obligation, to report once all
    /// obligations are checked.
    mismatches: Vec<Mismatch>,

    /// The direct bullets that document mapped calls instead of the call bullets that should.
    mapped_placements: Vec<MappedPlacement>,

    /// The callee groups with a mismatch.
    mismatched_groups: HashSet<usize>,

    /// The callee groups with a missing finding.
    missing_groups: HashSet<usize>,

    findings: Vec<Finding>,
}

/// An obligation whose paired bullets all have an `as` clause that doesn't fit it.
struct Mismatch {
    obligation_index: usize,
    bullets: MismatchedBullets,
}

/// A direct bullet that names an error that the body maps calls' errors into, instead of call
/// bullets for those calls.
struct MappedPlacement {
    bullet_index: usize,
    mapped_calls: Vec<MappedCall>,
}

/// A call whose errors the body maps, with the call bullet that documents it.
struct MappedCall {
    /// The callee as messages name it.
    callee: String,

    suggestion: String,

    /// Whether the suggestion has the `<type>` placeholder of a method call on another receiver.
    has_type_placeholder: bool,
}

/// The bullets paired with a [`Mismatch`]'s obligation, in increasing order.
#[derive(Debug, Clone)]
enum MismatchedBullets {
    Direct { bullet_indices: Vec<usize> },
    Call { bullet_indices: Vec<usize> },
}

/// Identifies one error of one obligation, by the obligation's index among the unique obligations
/// and the error's index among the obligation's errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ErrorKey {
    obligation_index: usize,
    error_index: usize,
}

/// The pairings of a fn's obligations with its `# Errors` section, by bullet index.
struct Coverage {
    /// The errors that the body returns directly, and those its closures return, paired with the
    /// heads of the direct bullets.
    directs: Pairing<ErrorKey, usize>,

    /// The errors that the body maps calls' errors into, paired with the heads of the direct
    /// bullets.
    mapped: Pairing<ErrorKey, usize>,

    /// The callees, keyed by their obligation's index, paired with the call bullets' callees.
    calls: Pairing<usize, usize>,

    /// The callees, keyed by their obligation's index, paired with the heads of the direct bullets
    /// that name a function rather than an error.
    callee_heads: Pairing<usize, usize>,

    /// The call bullets for a callee that an earlier bullet is for, which pair with nothing.
    duplicate_calls: Vec<DuplicateCall>,

    groups: CallGroups,
}

/// A call bullet for a callee that an earlier call bullet is for.
struct DuplicateCall {
    duplicate: usize,

    /// The first bullet for the callee.
    first: usize,
}

/// The call obligations grouped by callee, as [`FnCheck::call_groups`] groups them.
#[derive(Default)]
struct CallGroups {
    /// The index of each call obligation's group.
    group_of: HashMap<usize, usize>,

    groups: Vec<CallGroup>,
}

impl CallGroups {
    /// # Returns
    ///
    /// The index and the group of the call obligation at `obligation_index`, or [`None`] for an
    /// obligation without a callee.
    fn group(&self, obligation_index: usize) -> Option<(usize, &CallGroup)> {
        let group_index = *self.group_of.get(&obligation_index)?;
        Some((group_index, &self.groups[group_index]))
    }
}

/// The call obligations of one callee.
#[derive(Default)]
struct CallGroup {
    /// The obligations' indices, in increasing order.
    members: Vec<usize>,

    mode: CallGroupMode,
}

impl CallGroup {
    /// # Returns
    ///
    /// What the `as` clause of the callee's bullet must say: the members' common requirement, or no
    /// `as` clause if the callee's errors leave the fn in more than one way.
    const fn requirement(&self) -> &AsRequirement {
        match &self.mode {
            CallGroupMode::Uniform(requirement) => requirement,
            CallGroupMode::Mixed { .. } => &AsRequirement::Absent,
        }
    }
}

/// How the errors of a group's callee leave the fn.
enum CallGroupMode {
    /// One way, which the members' common requirement describes.
    Uniform(AsRequirement),

    /// More than one way, each once, for messages, as [`ObligationKind::ways`] words them.
    Mixed { ways: Vec<String> },
}

impl Default for CallGroupMode {
    fn default() -> Self {
        Self::Uniform(AsRequirement::Absent)
    }
}

/// What makes two obligations the same one: an `EitherUnknown` is identified by its callee only,
/// since its mapper description is only for messages.
///
/// # Type Parameters
///
/// * `'check` - The lifetime of the obligation the key identifies.
#[derive(PartialEq, Eq, Hash)]
enum ObligationKey<'check> {
    Direct {
        error: &'check Spellings,
        mapping: &'check Mapping,
    },
    Forward {
        callee: &'check CalleeSpellings,
        mapping: &'check Mapping,
    },
    Either {
        callee: &'check CalleeSpellings,
        errors: &'check Vec<Spellings>,
    },
    EitherUnknown {
        callee: &'check CalleeSpellings,
    },
    HelperError {
        helper: &'check Spellings,
        error_type: &'check Option<SymbolPath>,
    },
    ReturnedFrom {
        builder: &'check CalleePath,
        error_type: &'check Option<SymbolPath>,
        mapping: &'check Mapping,
    },
}

impl<'check> ObligationKey<'check> {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The key of `kind`.
    const fn new(kind: &'check ObligationKind) -> Self {
        match kind {
            ObligationKind::Direct { error, mapping } => Self::Direct { error, mapping },
            ObligationKind::Forward { callee, mapping } => Self::Forward { callee, mapping },
            ObligationKind::Either { callee, errors } => Self::Either { callee, errors },
            ObligationKind::EitherUnknown { callee, .. } => Self::EitherUnknown { callee },
            ObligationKind::HelperError { helper, error_type } => {
                Self::HelperError { helper, error_type }
            }
            ObligationKind::ReturnedFrom {
                builder,
                error_type,
                mapping,
            } => Self::ReturnedFrom {
                builder,
                error_type,
                mapping,
            },
        }
    }
}

/// Checks the `# Errors` section of a trait method declaration, which is a contract in one of two
/// forms: only a `Returned directly` subsection, whose heads aren't compared with any body, or
/// exactly [`IMPLEMENTATIONS_SENTENCE`]. Other prose before the subsection is reported.
///
/// # Returns
///
/// The section's format findings, and a finding for a section in neither form, for the sentence
/// next to a subsection, for other prose before the subsection, for each other subsection, for each
/// forwarded call written under `Returned directly`, and for each well-formed bullet with an `as`
/// clause in an `anyhow` fn, or with an `as` clause that names more than one target in any other
/// fn.
fn contract_findings(fn_item: &FnItem<'_>, section: &ErrorsSection) -> Vec<Finding> {
    let level = section.level;
    let contract_forms = format!(
        "either only a `{}` subsection or exactly \"{IMPLEMENTATIONS_SENTENCE}\"",
        SubsectionKind::ReturnedDirectly.heading(level)
    );
    let mut findings: Vec<Finding> = format_findings(fn_item, section, false).collect();
    match section.shape {
        SectionShape::NoSubsections {
            is_contract_sentence: true,
        } => {}
        SectionShape::NoSubsections {
            is_contract_sentence: false,
        }
        | SectionShape::Empty => findings.push(Finding {
            position: section.first_content.unwrap_or(section.header),
            message: format!("a trait method declaration's `# Errors` section is {contract_forms}"),
        }),
        SectionShape::Subsections => {
            let mut prose = section.preamble_prose.iter().peekable();
            if prose
                .clone()
                .any(|paragraph| paragraph == IMPLEMENTATIONS_SENTENCE)
            {
                findings.push(Finding {
                    position: section.first_content.unwrap_or(section.header),
                    message: format!(
                        "a trait method declaration's `# Errors` section is {contract_forms}, not \
                         both; remove one"
                    ),
                });
            } else if prose.peek().is_some() {
                findings.push(Finding {
                    position: section.first_content.unwrap_or(section.header),
                    message: format!(
                        "a trait method declaration's `# Errors` section is {contract_forms}; \
                         remove the prose before the subsections"
                    ),
                });
            }
            for subsection in &section.subsections {
                if subsection.kind != SubsectionKind::ReturnedDirectly {
                    findings.push(Finding {
                        position: subsection.position,
                        message: format!(
                            "a trait method declaration's contract has only a `{}` subsection; \
                             remove `{}`",
                            SubsectionKind::ReturnedDirectly.heading(level),
                            subsection.kind.heading(level)
                        ),
                    });
                }
            }
            for bullet in &section.call_bullets {
                if bullet.status == BulletStatus::Misplaced {
                    findings.push(Finding {
                        position: bullet.position,
                        message: format!(
                            "a trait method declaration's contract lists errors, not forwarded \
                             calls; replace \"{}'s errors\" with the errors it returns",
                            bullet.reference()
                        ),
                    });
                }
            }
            let placed_with_as = section.direct_bullets.iter().filter(|bullet| {
                bullet.status == BulletStatus::Placed && bullet.as_targets.is_some()
            });
            if fn_item.is_anyhow {
                findings
                    .extend(placed_with_as.map(|bullet| anyhow_as_finding(&fn_item.name, bullet)));
            } else {
                findings.extend(
                    placed_with_as
                        .filter(|bullet| {
                            bullet
                                .as_targets
                                .as_ref()
                                .is_some_and(|targets| targets.len() > 1)
                        })
                        .map(|bullet| Finding {
                            position: bullet.position,
                            message: format!(
                                "an `as` clause names one target, but \"{}\" names more than one; \
                                 write \"{}\" and name the targets in the free text",
                                bullet.quoted(),
                                direct_suggestion(&bullet.head, &AsRequirement::Absent)
                            ),
                        }),
                );
            }
        }
    }
    findings
}

/// # Type Parameters
///
/// * `'section` - The lifetime of the fn and its section.
///
/// # Returns
///
/// The format findings of `section`, the section of `fn_item`, as findings, worded as
/// [`format_message`] words them given `has_own_depth_opaque_site`.
fn format_findings<'section>(
    fn_item: &'section FnItem<'_>,
    section: &'section ErrorsSection,
    has_own_depth_opaque_site: bool,
) -> impl Iterator<Item = Finding> + 'section {
    section
        .format_findings
        .iter()
        .map(move |format_finding| Finding {
            position: format_finding.position,
            message: format_message(
                &format_finding.kind,
                fn_item,
                section.level,
                has_own_depth_opaque_site,
            ),
        })
}

/// # Type Parameters
///
/// * `FactKeyType` - The key of the paired facts.
///
/// # Returns
///
/// The indices of the documented paths paired with `fact` in `pairing`, in increasing order.
fn sorted_docs<FactKeyType: Copy + Eq>(
    pairing: &Pairing<FactKeyType, usize>,
    fact: FactKeyType,
) -> Vec<usize> {
    let mut docs: Vec<usize> = pairing
        .pairs
        .iter()
        .filter(|(fact_key, _)| *fact_key == fact)
        .map(|(_, doc_key)| *doc_key)
        .collect();
    docs.sort_unstable();
    docs.dedup();
    docs
}

/// # Type Parameters
///
/// * `DocKeyType` - The key of the documented paths.
///
/// # Returns
///
/// The indices of the facts paired with the documented path `doc` in `pairing`, in increasing
/// order.
fn sorted_facts<DocKeyType: Copy + Eq>(
    pairing: &Pairing<usize, DocKeyType>,
    doc: DocKeyType,
) -> Vec<usize> {
    let mut facts: Vec<usize> = pairing
        .pairs
        .iter()
        .filter(|(_, doc_key)| *doc_key == doc)
        .map(|(fact_key, _)| *fact_key)
        .collect();
    facts.sort_unstable();
    facts.dedup();
    facts
}

/// # Returns
///
/// The obligations without duplicates by [`ObligationKey`], keeping the first site of each.
fn unique_obligations(obligations: &[Obligation]) -> Vec<&Obligation> {
    let mut seen = HashSet::new();
    obligations
        .iter()
        .filter(|obligation| seen.insert(ObligationKey::new(&obligation.kind)))
        .collect()
}

/// # Returns
///
/// The finding of `bullet`, a direct bullet with an `as` clause in the `anyhow` fn `fn_name`, at
/// the bullet, which suggests the bullet without the clause.
fn anyhow_as_finding(fn_name: &str, bullet: &DirectBullet) -> Finding {
    Finding {
        position: bullet.position,
        message: anyhow_as_message(
            fn_name,
            &bullet.quoted(),
            &direct_suggestion(&bullet.head, &AsRequirement::Absent),
        ),
    }
}

/// # Returns
///
/// The message of a bullet with an `as` clause in the `anyhow` fn `fn_name`, which quotes the
/// bullet as `quoted` and suggests `suggestion`, the bullet without the clause.
fn anyhow_as_message(fn_name: &str, quoted: &str, suggestion: &str) -> String {
    format!(
        "`{fn_name}` is an `anyhow` fn, whose bullets take no `as` clause, but \"{quoted}\" has \
         one; write \"{suggestion}\""
    )
}

/// # Returns
///
/// `paths` as intra-doc links joined with `separator`, such as ``[`A`] or [`B`]``.
fn join_links(paths: &[SymbolPath], separator: &str) -> String {
    paths
        .iter()
        .map(|path| format!("[`{path}`]"))
        .collect::<Vec<_>>()
        .join(separator)
}

/// # Returns
///
/// What the `as` clause must say for an error mapped into `errors`: their one target, as
/// [`mapped_targets`] gives it, or no `as` clause if they name more than one.
fn target_requirement(errors: &[Spellings]) -> AsRequirement {
    match <[_; 1]>::try_from(mapped_targets(errors)) {
        Ok([spellings]) => AsRequirement::Target { spellings },
        Err(_) => AsRequirement::Absent,
    }
}

/// # Returns
///
/// The `as` clause that fits `requirement`, such as ``, as [`E::A`]``, with `[..]` for a target
/// that isn't checked, or nothing if the bullet may take none.
fn as_clause_text(requirement: &AsRequirement) -> String {
    match requirement {
        AsRequirement::Absent => String::new(),
        AsRequirement::Target { spellings } => spellings
            .first()
            .map_or_default(|primary| format!(", as [`{primary}`]")),
        AsRequirement::TypeOrVariants { error_type } => format!(", as [`{error_type}`]"),
        AsRequirement::Unchecked => ", as [..]".to_owned(),
    }
}

/// # Returns
///
/// The hint that follows a suggestion with a `[..]` placeholder, for a requirement whose targets
/// aren't checked, or nothing for any other requirement.
const fn placeholder_hint(requirement: &AsRequirement) -> &'static str {
    match requirement {
        AsRequirement::Unchecked => ", naming what the errors become in place of `[..]`",
        AsRequirement::Absent
        | AsRequirement::Target { .. }
        | AsRequirement::TypeOrVariants { .. } => "",
    }
}

/// # Returns
///
/// How a bullet's `as` clause with `as_targets`, or none if [`None`], reads in a message, such as
/// ``says ", as [`E::A`]"``.
fn describe_as_clause(as_targets: Option<&[SymbolPath]>) -> String {
    as_targets.map_or_else(
        || "has no `as` clause".to_owned(),
        |targets| format!("says \", as {}\"", join_links(targets, " or ")),
    )
}

/// # Returns
///
/// How the `as` clause with `as_targets` of a bullet that doesn't fit `requirement` reads in a
/// message, as [`describe_as_clause`] words it. A clause that names more than one target, while
/// `requirement` asks for one, says so.
fn describe_mismatched_as_clause(
    as_targets: Option<&[SymbolPath]>,
    requirement: &AsRequirement,
) -> String {
    let description = describe_as_clause(as_targets);
    if *requirement != AsRequirement::Absent && as_targets.is_some_and(|targets| targets.len() > 1)
    {
        format!("{description}, which names more than one target")
    } else {
        description
    }
}

/// # Returns
///
/// The head that the bullet of `built_error` is suggested with: the error's type, or the type of a
/// constructor fn `Type::ctor`, or [`None`] if neither is known.
fn suggested_builder_head(built_error: &BuiltError<'_>) -> Option<SymbolPath> {
    built_error.error_type.cloned().or_else(|| {
        let builder = built_error.builder;
        (builder.form != CallForm::Local)
            .then(|| builder.path.parent())
            .flatten()
            .filter(|parent| is_upper_camel_case(parent.last()))
    })
}

/// # Returns
///
/// A builder bullet with the head `head`, the builder `reference` as written and the `as` clause
/// `as_clause`, which may be empty, such as ``* [`E`] returned from [`f`], as [`O`], if ...``.
fn builder_bullet_suggestion(head: &str, reference: &str, as_clause: &str) -> String {
    if as_clause.is_empty() {
        format!("* [`{head}`]{RETURNED_FROM} {reference} if ...")
    } else {
        format!("* [`{head}`]{RETURNED_FROM} {reference}{as_clause}, if ...")
    }
}

/// # Returns
///
/// The direct bullet for `head` with an `as` clause that fits `requirement`, such as
/// ``* [`X::V`], as [`E`], if ...``.
fn direct_suggestion(head: &SymbolPath, requirement: &AsRequirement) -> String {
    match requirement {
        AsRequirement::Absent => {
            format!("* [`{head}`] if ...")
        }
        _ => format!("* [`{head}`]{}, if ...", as_clause_text(requirement)),
    }
}

/// # Returns
///
/// The message of a format finding of `kind`, in the `Errors` section at `level` of `fn_item`. A
/// bullet that names no function but names a parameter of the fn in a bare code span is told to
/// forward that parameter, as [`unnamed_call_message`] words it. An empty `Forwarded from values`
/// subsection of a fn that has an opaque site at its own depth, which `errors-doc-opaque` requires
/// the subsection for once the site is confirmed, isn't told that it may be removed.
fn format_message(
    kind: &FormatFindingKind,
    fn_item: &FnItem<'_>,
    level: usize,
    has_own_depth_opaque_site: bool,
) -> String {
    let directs = SubsectionKind::ReturnedDirectly.heading(level);
    let calls = SubsectionKind::ForwardedFromCalls.heading(level);
    let values = SubsectionKind::ForwardedFromValues.heading(level);
    match kind {
        FormatFindingKind::UnknownSubsection {
            title,
            suggestion: Some(suggestion),
        } => format!(
            "`{title}` isn't an `# Errors` subsection; write the heading as `{}`",
            suggestion.heading(level)
        ),
        FormatFindingKind::UnknownSubsection {
            title,
            suggestion: None,
        } => format!(
            "`{title}` isn't an `# Errors` subsection, and its content documents nothing; use \
             `{directs}`, `{calls}` or `{values}`"
        ),
        FormatFindingKind::SubsectionLevel { kind, level: found } => format!(
            "write `{} {}` one level below the `Errors` header, as `{}`",
            "#".repeat(*found),
            kind.title(),
            kind.heading(level)
        ),
        FormatFindingKind::SubsectionOrder { kind } => format!(
            "the subsections go in the order `{directs}`, `{calls}`, `{values}`; move `{}` up",
            kind.heading(level)
        ),
        FormatFindingKind::DuplicateSubsection { kind } => format!(
            "the section has a second `{}` subsection; merge them",
            kind.heading(level)
        ),
        FormatFindingKind::EmptySubsection {
            kind: SubsectionKind::ForwardedFromValues,
        } if has_own_depth_opaque_site => format!(
            "`{values}` documents nothing; describe the errors of the values that `{}` forwards",
            fn_item.name
        ),
        FormatFindingKind::EmptySubsection { kind } => format!(
            "`{}` documents nothing; add its bullets or remove the subsection",
            kind.heading(level)
        ),
        FormatFindingKind::BulletOutsideSubsection => format!(
            "this bullet is outside the subsections and documents nothing; move it to `{directs}` \
             or `{calls}`"
        ),
        FormatFindingKind::DuplicateSection => {
            "the docstring has a second `# Errors` section at the same level; merge them".to_owned()
        }
        FormatFindingKind::UnlinkedHead => "start the bullet with a link to the error it \
                                            documents, such as \"* [`Error::NotFound`] if ...\""
            .to_owned(),
        FormatFindingKind::MultipleHeads { heads } => format!(
            "a bullet documents one error; write a bullet for each of {}",
            join_links(heads, " and ")
        ),
        FormatFindingKind::UnnamedBuilder => "`returned from` names the callable that builds the \
                                              error; follow it with a parameter in a code span or \
                                              a link to a function, such as \"* [`Error`] \
                                              returned from `not_found` if ...\""
            .to_owned(),
        FormatFindingKind::UnnamedCall { code_names } => unnamed_call_message(code_names, fn_item),
        FormatFindingKind::ForwardNamesType { path } => format!(
            "\"[`{path}`]'s errors\" names a type, not a function; name the function whose errors \
             are forwarded, or write \"* [`{path}`] if ...\" under `{directs}` for an error the \
             fn returns"
        ),
        FormatFindingKind::MultipleCallees { callees } => format!(
            "a bullet documents one call; write a bullet for each of {}",
            join_links(callees, " and ")
        ),
        FormatFindingKind::MalformedCallBullet { callee } => format!(
            "write \"* {}'s errors.\", followed by \", as [`E::V`]\" if the errors are mapped \
             explicitly",
            callee.quoted()
        ),
        FormatFindingKind::UnlinkedAsTarget => "name each `as` target with an intra-doc link, \
                                                such as \", as [`Error::Sql`]\""
            .to_owned(),
        FormatFindingKind::CallBulletOrder => "list the bullets without `as` before the bullets \
                                               with `as`; move this bullet up"
            .to_owned(),
    }
}

/// # Returns
///
/// The message of the format finding of a `Forwarded from calls` bullet of `fn_item` that names no
/// function, whose code spans name `code_names`. If one of them is a parameter of the fn, the
/// bullet is told to forward it.
fn unnamed_call_message(code_names: &[String], fn_item: &FnItem<'_>) -> String {
    let callee = code_names
        .iter()
        .find(|name| fn_item.param_names.contains(name))
        .map_or_else(
            || "[`path::to::func`]".to_owned(),
            |param_name| format!("`{param_name}`"),
        );
    format!("this bullet names no function; write \"* {callee}'s errors.\"")
}

/// Reports the `# Errors` section of `unfailing_fn`, which can't fail, at the section's header,
/// with how the fn ends. A misspelled `# Errors:` header is no section.
///
/// # Returns
///
/// The finding, or [`None`] if the fn's docstring has no `# Errors` section.
fn stale_section_finding(unfailing_fn: &UnfailingFn<'_>) -> Option<Finding> {
    let section = errors_section::parse(&doc_lines::collect(unfailing_fn.attrs))?;
    let ending = match unfailing_fn.returns {
        ErrorFreeReturn::Nothing => "returns nothing",
        ErrorFreeReturn::Never => "never returns",
    };
    Some(Finding {
        position: section.header,
        message: format!(
            "`{}` {ending}, so it can't fail; remove its `{} Errors` section",
            unfailing_fn.name,
            "#".repeat(section.level)
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::Width;
    use crate::line_ranges::LineSpan;
    use crate::rules::errors_doc::errors_section::FORWARDED_FROM_CALLS;
    use crate::rules::errors_doc::errors_section::RETURNED_DIRECTLY;
    use crate::syntax::test_code::TestModuleCache;

    const NO_SUBSECTIONS_MESSAGE: &str = "has no subsection";

    /// The two bullets of a `load` fn that returns `Err(Outer::State(Inner::Missing))`: the error,
    /// on line 7, and data of it, on line 8.
    const STATE_BULLETS: [&str; 2] = [
        "[`Outer::State`] if the state is missing.",
        "[`Inner::Missing`] if the state is missing.",
    ];

    /// The finding of the second of [`STATE_BULLETS`] in a `load` fn that builds
    /// `Outer::State(Inner::Missing)`.
    const INNER_MISSING_DATA: &str = "8:1: [`Inner::Missing`] names data of [`Outer::State`], \
                                      which is the head of the error that `load` builds; remove \
                                      the bullet";

    /// Checks `source_text` as a file that no other file declares.
    ///
    /// # Returns
    ///
    /// Each finding as `<line>:<column>: <message>`, sorted by position, without the findings of a
    /// section that has no subsection, which [`all_findings`] reports too.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse.
    fn checked(source_text: &str) -> Vec<String> {
        all_findings(source_text)
            .into_iter()
            .filter(|finding| !finding.contains(NO_SUBSECTIONS_MESSAGE))
            .collect()
    }

    fn all_findings(source_text: &str) -> Vec<String> {
        syn::parse_file(source_text).expect("valid file");
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let mut diagnostics = Checker::new(false).check(&context);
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
    /// The doc lines of an `# Errors` section with `direct` bullets under `Returned directly` and
    /// `calls` bullets under `Forwarded from calls`, each subsection only if it has bullets, with
    /// each line prefixed by `indent` and `///`.
    fn errors_doc(indent: &str, direct: &[&str], calls: &[&str]) -> String {
        let mut lines = vec![format!("{indent}/// # Errors")];
        for (title, bullets) in [(RETURNED_DIRECTLY, direct), (FORWARDED_FROM_CALLS, calls)] {
            if bullets.is_empty() {
                continue;
            }
            lines.extend([
                format!("{indent}///"),
                format!("{indent}/// ## {title}"),
                format!("{indent}///"),
            ]);
            lines.extend(
                bullets
                    .iter()
                    .map(|bullet| format!("{indent}/// * {bullet}")),
            );
        }
        lines.push(String::new());
        lines.join("\n")
    }

    /// # Returns
    ///
    /// A fn named `subject` whose `# Errors` section has `direct` bullets under `Returned directly`
    /// and `calls` bullets under `Forwarded from calls`, and whose body is `body`. With one
    /// subsection of `n` bullets, they are on lines 7 to `6 + n`, and the body starts on line
    /// `8 + n`.
    fn subject(direct: &[&str], calls: &[&str], body: &str) -> String {
        format!(
            "/// Does things.\n///\n{}fn subject() -> Result<(), Error> {{\n{body}\n}}\n",
            errors_doc("", direct, calls)
        )
    }

    /// # Returns
    ///
    /// A fn `load(params) -> return_type` whose `# Errors` section has `direct` bullets under
    /// `Returned directly` and `calls` bullets under `Forwarded from calls`, and whose body is
    /// `body`. The bullets start on line 7.
    fn loader(
        direct: &[&str],
        calls: &[&str],
        params: &str,
        return_type: &str,
        body: &str,
    ) -> String {
        format!(
            "/// Loads the state.\n///\n{}pub fn load({params}) -> {return_type} {{\n{body}\n}}\n",
            errors_doc("", direct, calls)
        )
    }

    #[test]
    fn missing_direct_error_and_its_satisfied_twin() {
        let body = "    load()?;\n    Err(Error::NotFound)";
        assert_eq!(
            checked(&subject(&[], &["[`load`]'s errors."], body)),
            [
                "10:5: `subject` returns [`Error::NotFound`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`Error::NotFound`] if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::NotFound`] if the thing is missing."],
                &["[`load`]'s errors."],
                body
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn missing_call_and_its_satisfied_twin() {
        let body = "    self.store.load().await?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], body)),
            [
                "5:28: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`<type>::load`]'s errors.\", with the method's type or \
                 trait in place of `<type>`"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`Store::load`]'s errors."], body)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn mapped_calls_need_their_mapping_as_an_as_clause() {
        let body = "    serialize(x).map_err(InternalError::TaskOutputs)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], body)),
            [
                "5:53: `subject` maps errors from `serialize` into \
                 [`InternalError::TaskOutputs`], but `Forwarded from calls` has no bullet for it; \
                 add \"* [`serialize`]'s errors, as [`InternalError::TaskOutputs`].\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`serialize`]'s errors, as [`InternalError::TaskOutputs`]."],
                body
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(&[], &["[`serialize`]'s errors."], body)),
            [
                "7:1: `subject` maps errors from `serialize` into [`InternalError::TaskOutputs`], \
                 but its bullet has no `as` clause; write \"* [`serialize`]'s errors, as \
                 [`InternalError::TaskOutputs`].\""
            ]
        );
    }

    /// # Returns
    ///
    /// The findings of a `subject` with `body` whose `# Errors` section has only `bullet` under
    /// `Forwarded from calls`, as [`checked`] gives them.
    fn mismatch(bullet: &str, body: &str) -> Vec<String> {
        checked(&subject(&[], &[bullet], body))
    }

    #[test]
    fn implicit_forwards_reject_as_clauses_and_mapped_ones_need_their_variants() {
        let implicit = "    call()?;\n    Ok(())";
        assert_eq!(
            mismatch("[`call`]'s errors.", implicit),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch("[`call`]'s errors, as [`Error`].", implicit),
            [
                "7:1: `subject` forwards errors from `call` without mapping them explicitly, but \
                 its bullet says \", as [`Error`]\"; write \"* [`call`]'s errors.\""
            ]
        );
        for body in
            [
                "    call().map_err(Error::V)?;\n    Ok(())",
                "    call().map_err(|e| Error::V(e))?;\n    Ok(())",
                "    match call() {\n        Err(e) => Err(Error::V(e)),\n        Ok(()) => \
                 Ok(()),\n    }",
                "    call().or_else(|e| Err(Error::V(e)))?;\n    Ok(())",
            ]
        {
            assert_eq!(
                mismatch("[`call`]'s errors, as [`Error::V`].", body),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                mismatch("[`call`]'s errors.", body),
                [
                    "7:1: `subject` maps errors from `call` into [`Error::V`], but its bullet has \
                     no `as` clause; write \"* [`call`]'s errors, as [`Error::V`].\""
                ],
                "`{body}`"
            );
            assert_eq!(
                mismatch("[`call`]'s errors, as [`Error::W`].", body),
                [
                    "7:1: `subject` maps errors from `call` into [`Error::V`], but its bullet \
                     says \", as [`Error::W`]\"; write \"* [`call`]'s errors, as [`Error::V`].\""
                ],
                "`{body}`"
            );
        }
        let several =
            "    call().map_err(|e| if e.a() { Error::A } else { Error::B })?;\n    Ok(())";
        assert_eq!(
            mismatch("[`call`]'s errors.", several),
            Vec::<String>::new()
        );
        for (bullet, said) in [
            (
                "[`call`]'s errors, as [`Error::A`] or [`Error::B`].",
                "[`Error::A`] or [`Error::B`]",
            ),
            ("[`call`]'s errors, as [`Error::A`].", "[`Error::A`]"),
        ] {
            assert_eq!(
                mismatch(bullet, several),
                [format!(
                    "7:1: `subject` forwards errors from `call` in more than one way (mapped into \
                     [`Error::A`] and mapped into [`Error::B`]), which takes no `as` clause, but \
                     its bullet says \", as {said}\"; write \"* [`call`]'s errors.\""
                )],
                "`{bullet}`"
            );
        }
    }

    #[test]
    fn errors_respelled_by_a_same_file_from_need_no_as_clause() {
        for body in ["Err(Inner::X.into())", "Err(Error::from(Inner::X))"] {
            let source_text = |bullet: &str| {
                format!(
                    "pub enum Error {{\n    Sql(Inner),\n}}\n\nimpl From<Inner> for Error {{\n    \
                     fn from(e: Inner) -> Self {{\n        Error::Sql(e)\n    }}\n}}\n\n/// Does \
                     things.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// * \
                     {bullet}\nfn subject() -> Result<(), Error> {{\n    {body}\n}}\n"
                )
            };
            for bullet in ["[`Error::Sql`] if x.", "[`Inner::X`] if x."] {
                assert_eq!(
                    checked(&source_text(bullet)),
                    Vec::<String>::new(),
                    "`{body}` with `{bullet}`"
                );
            }
            assert_eq!(
                checked(&source_text("[`Inner::X`], as [`Error::Sql`], if x.")),
                [
                    "17:1: `subject` returns [`Error::Sql`] directly, converted from [`Inner::X`] \
                     by a `From` conversion of this file, which needs no `as`, but its bullet \
                     says \", as [`Error::Sql`]\"; write \"* [`Error::Sql`] if ...\""
                ],
                "`{body}`"
            );
        }
    }

    #[test]
    fn conversions_may_name_a_variant_of_their_target_type() {
        let into = "    call().map_err(Into::into)?;\n    Ok(())";
        assert_eq!(
            mismatch("[`call`]'s errors, as [`Error::Db`].", into),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch(
                "[`call`]'s errors, as [`Error::Db`] or [`Error::Io`].",
                into
            ),
            [
                "7:1: `subject` converts errors from `call` into [`Error`], but its bullet says \
                 \", as [`Error::Db`] or [`Error::Io`]\", which names more than one target; write \
                 \"* [`call`]'s errors, as [`Error`].\""
            ]
        );
        assert_eq!(
            mismatch("[`call`]'s errors, as [`Other::Db`].", into),
            [
                "7:1: `subject` converts errors from `call` into [`Error`], but its bullet says \
                 \", as [`Other::Db`]\"; write \"* [`call`]'s errors, as [`Error`].\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`DbError::Corrupted`], as [`Error::Db`], if the DB is corrupted."],
                &[],
                "    return Err(DbError::Corrupted.into());"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch(
                "[`call`]'s errors, as [`Error::V`].",
                "    call().map_err(Error::W)?;\n    Ok(())"
            ),
            [
                "7:1: `subject` maps errors from `call` into [`Error::W`], but its bullet says \
                 \", as [`Error::V`]\"; write \"* [`call`]'s errors, as [`Error::W`].\""
            ]
        );
    }

    #[test]
    fn conversions_need_their_target_type_as_an_as_clause() {
        for (body, target) in [
            ("    call().map_err(Into::into)?;\n    Ok(())", "Error"),
            ("    call().map_err(From::from)?;\n    Ok(())", "Error"),
            ("    call().map_err(|e| e.into())?;\n    Ok(())", "Error"),
            ("    call().map_err(Other::from)?;\n    Ok(())", "Other"),
            (
                "    call().map_err(|e| Other::from(e))?;\n    Ok(())",
                "Other",
            ),
        ] {
            assert_eq!(
                mismatch(&format!("[`call`]'s errors, as [`{target}`]."), body),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                mismatch("[`call`]'s errors.", body),
                [format!(
                    "7:1: `subject` converts errors from `call` into [`{target}`], but its bullet \
                     has no `as` clause; write \"* [`call`]'s errors, as [`{target}`].\""
                )],
                "`{body}`"
            );
        }
        assert_eq!(
            mismatch(
                "[`call`]'s errors.",
                "    call().map_err(|e| e)?;\n    Ok(())"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn bound_calls_keep_the_mapping_of_their_error_adaptors() {
        let forms = [
            "    let r = call()ADAPTOR;\n    r?;\n    Ok(())",
            "    let r = call()ADAPTOR;\n    r",
            "    let r = call()ADAPTOR;\n    let s = r;\n    s?;\n    Ok(())",
            "    let r = call()ADAPTOR;\n    match r {\n        Ok(()) => Ok(()),\n        Err(e) \
             => Err(e),\n    }",
            "    match call()ADAPTOR {\n        Ok(()) => Ok(()),\n        r => r,\n    }",
            "    let Err(e) = call()ADAPTOR else {\n        return Ok(());\n    };\n    Err(e)",
            "    let r = call();\n    rADAPTOR?;\n    Ok(())",
        ];
        for (adaptor, target, described) in [
            (
                ".map_err(Error::V)",
                "Error::V",
                "maps errors from `call` into [`Error::V`]",
            ),
            (
                ".map_err(Into::into)",
                "Error",
                "converts errors from `call` into [`Error`]",
            ),
            (
                ".context(\"c\")",
                "anyhow::Error",
                "wraps errors from `call` in an [`anyhow::Error`]",
            ),
        ] {
            for form in forms {
                let body = form.replace("ADAPTOR", adaptor);
                let as_bullet = format!("[`call`]'s errors, as [`{target}`].");
                assert_eq!(
                    mismatch(&as_bullet, &body),
                    Vec::<String>::new(),
                    "`{body}`"
                );
                assert_eq!(
                    mismatch("[`call`]'s errors.", &body),
                    [format!(
                        "7:1: `subject` {described}, but its bullet has no `as` clause; write \"* \
                         {as_bullet}\""
                    )],
                    "`{body}`"
                );
            }
        }
        for (form, adaptor) in forms.iter().flat_map(|form| {
            [
                ".map_err(Error::V)",
                ".map_err(Into::into)",
                ".context(\"c\")",
            ]
            .map(|adaptor| (form, adaptor))
        }) {
            let body = form.replace("ADAPTOR", adaptor);
            let anyhow_fn = |bullet: &str| {
                checked(
                    &subject(&[], &[bullet], &body)
                        .replace("Result<(), Error>", "anyhow::Result<()>"),
                )
            };
            assert_eq!(
                anyhow_fn("[`call`]'s errors."),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                anyhow_fn("[`call`]'s errors, as [`anyhow::Error`]."),
                [
                    "7:1: `subject` is an `anyhow` fn, whose bullets take no `as` clause, but \
                     \"[`call`]'s errors, as [`anyhow::Error`]\" has one; write \"* [`call`]'s \
                     errors.\""
                ],
                "`{body}`"
            );
        }
    }

    #[test]
    fn adaptors_on_and_then_chains_map_the_errors_of_both_sides() {
        for (body, target, column, described) in [
            (
                "    call().and_then(|_| other()).map_err(|_| Error::V)?;\n    Ok(())",
                "Error::V",
                55,
                "maps errors from `call` into [`Error::V`]",
            ),
            (
                "    call().and_then(other).map_err(Into::into)?;\n    Ok(())",
                "Error",
                47,
                "converts errors from `call` into [`Error`]",
            ),
            (
                "    call().and_then(|_| other()).context(\"c\")?;\n    Ok(())",
                "anyhow::Error",
                46,
                "wraps errors from `call` in an [`anyhow::Error`]",
            ),
        ] {
            let bullets = [
                format!("[`call`]'s errors, as [`{target}`]."),
                format!("[`other`]'s errors, as [`{target}`]."),
            ];
            assert_eq!(
                checked(&subject(&[], &[&bullets[0], &bullets[1]], body)),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                checked(&subject(&[], &[&bullets[1]], body)),
                [format!(
                    "9:{column}: `subject` {described}, but `Forwarded from calls` has no bullet \
                     for it; add \"* {}\"",
                    bullets[0]
                )],
                "`{body}`"
            );
        }
        assert_eq!(
            checked(&subject(
                &[],
                &[],
                "    x.and_then(|v| Ok(v)).map_err(|_| Error::V)?;\n    Ok(())"
            )),
            [
                "5:48: `subject` returns [`Error::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Error::V`] if ...\""
            ]
        );
    }

    #[test]
    fn contexts_need_anyhow_error_and_unresolved_mappers_any_linked_as_clause() {
        let context = "    call().context(\"c\")?;\n    Ok(())";
        assert_eq!(
            mismatch("[`call`]'s errors, as [`anyhow::Error`].", context),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch("[`call`]'s errors.", context),
            [
                "7:1: `subject` wraps errors from `call` in an [`anyhow::Error`], but its bullet \
                 has no `as` clause; write \"* [`call`]'s errors, as [`anyhow::Error`].\""
            ]
        );
        let anyhow_fn = |bullet: &str| {
            checked(
                &subject(&[], &[bullet], context)
                    .replace("Result<(), Error>", "anyhow::Result<()>"),
            )
        };
        assert_eq!(anyhow_fn("[`call`]'s errors."), Vec::<String>::new());
        assert_eq!(
            anyhow_fn("[`call`]'s errors, as [`anyhow::Error`]."),
            [
                "7:1: `subject` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`call`]'s errors, as [`anyhow::Error`]\" has one; write \"* [`call`]'s \
                 errors.\""
            ]
        );
        let unresolved = "    call().map_err(to_status)?;\n    Ok(())";
        assert_eq!(
            mismatch("[`call`]'s errors, as [`Status`].", unresolved),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch("[`call`]'s errors.", unresolved),
            [
                "7:1: `subject` maps errors from `call` with `to_status`, which `errors-doc` \
                 can't resolve, but its bullet has no `as` clause; write \"* [`call`]'s errors, \
                 as [..].\", naming what the errors become in place of `[..]`"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[], unresolved)),
            [
                "5:30: `subject` maps errors from `call` with `to_status`, which `errors-doc` \
                 can't resolve, but `Forwarded from calls` has no bullet for it; add \"* \
                 [`call`]'s errors, as [..].\", naming what the errors become in place of `[..]`"
            ]
        );
        let same_named_helper = |bullet: &str| {
            checked(&format!(
                "{}fn helper(e: Inner) -> Error {{\n    Error::Sql(e)\n}}\n",
                subject(
                    &[],
                    &[bullet],
                    "    call().map_err(other::helper)?;\n    Ok(())"
                )
            ))
        };
        assert_eq!(
            same_named_helper("[`call`]'s errors, as [`Error::A`]."),
            Vec::<String>::new()
        );
        assert_eq!(
            same_named_helper("[`call`]'s errors."),
            [
                "7:1: `subject` maps errors from `call` with `other::helper`, which `errors-doc` \
                 can't resolve, but its bullet has no `as` clause; write \"* [`call`]'s errors, \
                 as [..].\", naming what the errors become in place of `[..]`"
            ]
        );
    }

    #[test]
    fn a_callee_takes_one_bullet_whatever_its_mappings() {
        let body = "    load()?;\n    load().map_err(Error::V)?;\n    Ok(())";
        let plain = "[`load`]'s errors.";
        let mapped = "[`load`]'s errors, as [`Error::V`].";
        assert_eq!(checked(&subject(&[], &[plain], body)), Vec::<String>::new());
        assert_eq!(
            checked(&subject(&[], &[plain, mapped], body)),
            [
                "8:1: \"[`load`]'s errors, as [`Error::V`]\" is another bullet for [`load`], \
                 which takes one bullet; remove it, and document its errors with \"* [`load`]'s \
                 errors.\""
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[mapped], body)),
            [
                "7:1: `subject` forwards errors from `load` in more than one way (unmapped and \
                 mapped into [`Error::V`]), which takes no `as` clause, but its bullet says \", \
                 as [`Error::V`]\"; write \"* [`load`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[], body)),
            [
                "5:11: `subject` forwards errors from `load` in more than one way (unmapped and \
                 mapped into [`Error::V`]), but `Forwarded from calls` has no bullet for it; add \
                 \"* [`load`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[plain, mapped, plain], body)),
            [
                "8:1: \"[`load`]'s errors, as [`Error::V`]\" is another bullet for [`load`], \
                 which takes one bullet; remove it, and document its errors with \"* [`load`]'s \
                 errors.\"",
                "9:1: \"[`load`]'s errors\" is another bullet for [`load`], which takes one \
                 bullet; remove it, and document its errors with \"* [`load`]'s errors.\"",
                "9:1: list the bullets without `as` before the bullets with `as`; move this \
                 bullet up"
            ]
        );
    }

    #[test]
    fn converted_direct_errors_need_their_target_as_an_as_clause() {
        let body = "    return Err(DbError::Corrupted.into());";
        assert_eq!(
            checked(&subject(
                &[
                    "[`Error::Unrelated`] if the moon is full.",
                    "[`Error::AlsoUnrelated`] if it rains."
                ],
                &[],
                body
            )),
            [
                "7:1: [`Error::Unrelated`] is documented under `Returned directly`, but `subject` \
                 never returns it directly; remove the bullet, or document the call that returns \
                 it under `Forwarded from calls`",
                "8:1: [`Error::AlsoUnrelated`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`",
                "10:12: `subject` returns [`DbError::Corrupted`] directly, converted into \
                 [`Error`], but `Returned directly` has no bullet for it; add \"* \
                 [`DbError::Corrupted`], as [`Error`], if ...\"",
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`DbError::Corrupted`], as [`Error`], if the DB is corrupted."],
                &[],
                body
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &["[`DbError::Corrupted`] if the DB is corrupted."],
                &[],
                body
            )),
            [
                "7:1: `subject` returns [`DbError::Corrupted`] directly, converted into \
                 [`Error`], but its bullet has no `as` clause; write \"* [`DbError::Corrupted`], \
                 as [`Error`], if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`], as [`Error`], if a."],
                &[],
                "    Err(Error::A)"
            )),
            [
                "7:1: `subject` returns [`Error::A`] directly without converting it, but its \
                 bullet says \", as [`Error`]\"; write \"* [`Error::A`] if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &[],
                "    Err(Error::A.into())"
            )),
            Vec::<String>::new()
        );

        let from_conversion = concat!(
            "enum DecodeError { Invalid(ProtocolError) }\n",
            "impl From<ProtocolError> for DecodeError {\n",
            "    fn from(error: ProtocolError) -> Self { Self::Invalid(error) }\n",
            "}\n",
            "/// Checks.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`DecodeError::Invalid`] if the count is wrong.\n",
            "fn subject() -> Result<(), DecodeError> {\n",
            "    Err(ProtocolError::Malformed(n).into())\n",
            "}\n",
        );
        assert_eq!(checked(from_conversion), Vec::<String>::new());
    }

    #[test]
    fn same_name_types_of_other_qualifiers_are_other_types() {
        let fixture = |direct: &[&str; 3], calls: &[&str; 2]| {
            let documented = |name: &str, direct: &[&str], calls: &[&str], signature: &str| {
                format!(
                    "/// Does things.\n///\n{}fn {name}() -> {signature} {{\n",
                    errors_doc("", direct, calls)
                )
            };
            [
                "enum Error { A }\n".to_owned(),
                documented("into_anyhow", &[direct[0]], &[], "anyhow::Result<()>"),
                "    Err(Error::A.into())\n}\n".to_owned(),
                documented("from_anyhow", &[direct[1]], &[], "anyhow::Result<()>"),
                "    Err(anyhow::Error::from(Error::A))\n}\n".to_owned(),
                documented("from_db", &[direct[2]], &[], "Result<(), Error>"),
                "    Err(db::Error::Corrupted.into())\n}\n".to_owned(),
                documented("as_type", &[], &[calls[0]], "anyhow::Result<()>"),
                "    load().map_err(Into::into)\n}\n".to_owned(),
                documented("as_variant", &[], &[calls[1]], "anyhow::Result<()>"),
                "    load().map_err(Into::into)\n}\n".to_owned(),
            ]
            .concat()
        };
        let load_as = |line: usize, fn_name: &str, target: &str| {
            anyhow_as(
                line,
                fn_name,
                &format!("[`load`]'s errors, as [`{target}`]"),
                "* [`load`]'s errors.",
            )
        };
        let error_a_as = |line: usize, fn_name: &str| {
            anyhow_as(
                line,
                fn_name,
                "[`Error::A`], as [`anyhow::Error`]",
                "* [`Error::A`] if ...",
            )
        };
        assert_eq!(
            checked(&fixture(
                &[
                    "[`Error::A`] if a.",
                    "[`Error::A`] if a.",
                    "[`db::Error::Corrupted`] if corrupted."
                ],
                &[
                    "[`load`]'s errors, as [`Error`].",
                    "[`load`]'s errors, as [`Error::A`]."
                ]
            )),
            [
                "28:1: `from_db` returns [`db::Error::Corrupted`] directly, converted into \
                 [`Error`], but its bullet has no `as` clause; write \"* \
                 [`db::Error::Corrupted`], as [`Error`], if ...\""
                    .to_owned(),
                load_as(38, "as_type", "Error"),
                load_as(48, "as_variant", "Error::A"),
            ]
        );
        assert_eq!(
            checked(&fixture(
                &[
                    "[`Error::A`], as [`anyhow::Error`], if a.",
                    "[`Error::A`], as [`anyhow::Error`], if a.",
                    "[`db::Error::Corrupted`], as [`Error`], if corrupted."
                ],
                &[
                    "[`load`]'s errors, as [`anyhow::Error`].",
                    "[`load`]'s errors, as [`anyhow::Error`]."
                ]
            )),
            [
                error_a_as(8, "into_anyhow"),
                error_a_as(18, "from_anyhow"),
                load_as(38, "as_type", "anyhow::Error"),
                load_as(48, "as_variant", "anyhow::Error"),
            ]
        );
    }

    #[test]
    fn same_name_types_of_other_qualifiers_are_other_types_in_contexts_and_helpers() {
        let context_and_helper = |call: &str, direct: &str| {
            format!(
                "enum Error {{ A }}\nfn db_error() -> db::Error {{\n    make()\n}}\n/// Does \
                 things.\n///\n{}fn context() -> Result<(), Error> {{\n    \
                 load().context(\"x\")?;\n    Ok(())\n}}\n/// Does things.\n///\n{}fn helper() -> \
                 Result<(), db::Error> {{\n    Err(db_error())\n}}\n",
                errors_doc("", &[], &[call]),
                errors_doc("", &[direct], &[]),
            )
        };
        assert_eq!(
            checked(&context_and_helper(
                "[`load`]'s errors, as [`Error`].",
                "[`Error::A`] if a."
            )),
            [
                "11:1: `context` wraps errors from `load` in an [`anyhow::Error`], but its bullet \
                 says \", as [`Error`]\"; write \"* [`load`]'s errors, as [`anyhow::Error`].\"",
                "22:1: [`Error::A`] is documented under `Returned directly`, but `helper` never \
                 returns it directly; remove the bullet, or document the call that returns it \
                 under `Forwarded from calls`",
                "24:5: `helper` returns the [`db::Error`] that `db_error` builds, but `Returned \
                 directly` has no bullet for it; add a bullet for the variant `db_error` builds, \
                 or \"* [`db::Error`] if ...\"",
            ]
        );
        assert_eq!(
            checked(&context_and_helper(
                "[`load`]'s errors, as [`anyhow::Error`].",
                "[`db::Error`] if a."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn wrapped_errors_and_conversions_into_an_unknown_type_name_their_target() {
        let wrapped = "    Err(Outer::V(Inner::X))";
        assert_eq!(
            checked(&subject(&["[`Outer::V`] if x."], &[], wrapped)),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &["[`Inner::X`], as [`Outer::V`], if x."],
                &[],
                wrapped
            )),
            [
                "7:1: `subject` returns [`Outer::V`] directly without converting it, but its \
                 bullet names [`Inner::X`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(&["[`Inner::X`] if x."], &[], wrapped)),
            [
                "7:1: [`Inner::X`] names data of [`Outer::V`], which is the head of the error \
                 that `subject` builds; remove the bullet",
                "9:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[], wrapped)),
            [
                "5:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\""
            ]
        );

        let unknown_own_type = "/// Does.\n///\n/// # Errors\n///\n/// ## Returned \
                                directly\n///\n/// * [`X::V`], as [`DbError`], if x.\nfn \
                                subject() -> DbResult<()> {\n    Err(X::V.into())\n}\n";
        assert_eq!(checked(unknown_own_type), Vec::<String>::new());
        assert_eq!(
            checked(&unknown_own_type.replace(", as [`DbError`],", "")),
            [
                "7:1: `subject` returns [`X::V`] directly, converted into an error type that \
                 `errors-doc` can't name, but its bullet has no `as` clause; write \"* [`X::V`], \
                 as [..], if ...\", naming what the errors become in place of `[..]`"
            ]
        );
    }

    #[test]
    fn anyhow_errors_are_returned_directly() {
        let anyhow_fn = |direct: &[&str]| {
            checked(
                &subject(
                    direct,
                    &[],
                    "    if a {\n        anyhow::bail!(\"a\");\n    }\n    anyhow::ensure!(b, \
                     \"b\");\n    Ok(())",
                )
                .replace("Result<(), Error>", "anyhow::Result<()>"),
            )
        };
        assert_eq!(
            anyhow_fn(&["[`anyhow::Error`] if:\n///   * `a` is set; or\n///   * `b` isn't."]),
            Vec::<String>::new()
        );
        assert_eq!(
            anyhow_fn(&[
                "[`anyhow::Error`] if `a` is set.",
                "[`anyhow::Error`] if `b` isn't."
            ]),
            Vec::<String>::new()
        );
        assert_eq!(
            anyhow_fn(&[]),
            [
                "6:9: `subject` returns [`anyhow::Error`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`anyhow::Error`] if ...\""
            ]
        );
    }

    #[test]
    fn bullets_in_the_other_subsection_are_reported_as_misplaced() {
        assert_eq!(
            checked(&subject(
                &["[`load`]'s errors."],
                &[],
                "    load()?;\n    Ok(())"
            )),
            [
                "7:1: \"[`load`]'s errors\" documents a forwarded call; move it to `Forwarded \
                 from calls`"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`Error::A`] if a."], "    Err(Error::A)")),
            [
                "7:1: [`Error::A`] documents an error rather than a forwarded call; move it to \
                 `Returned directly`"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`Error::A`] when a."], "    Ok(())")),
            [
                "7:1: [`Error::A`] documents an error rather than a forwarded call; move it to \
                 `Returned directly`"
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::Sql`] if the query fails."],
                &[],
                "    fetch_one().map_err(Error::Sql)?;\n    Ok(())"
            )),
            [
                "7:1: [`Error::Sql`] is what `subject` maps `fetch_one`'s errors into; replace \
                 the bullet with \"* [`fetch_one`]'s errors, as [`Error::Sql`].\" under \
                 `Forwarded from calls`"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[
                    "[`ClientError::JobNotFound`] if no job exists.",
                    "[`ClientError::Transport`] if the transport fails.",
                ],
                &[],
                "    self.orchestration.submit_job(id).await"
            )),
            [
                "7:1: [`ClientError::JobNotFound`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`",
                "8:1: [`ClientError::Transport`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`",
                "10:24: `subject` forwards errors from `submit_job`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`<type>::submit_job`]'s errors.\", with the \
                 method's type or trait in place of `<type>`",
            ]
        );
    }

    #[test]
    fn misplaced_heads_naming_a_call_are_told_to_document_the_call() {
        let forwards = "    load()?;\n    Ok(())";
        let maps = "    load().map_err(Error::Io)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &["[`load`] if it fails."], forwards)),
            [
                "7:1: [`load`] names a function whose errors `subject` forwards rather than an \
                 error; replace the bullet with \"* [`load`]'s errors.\" under `Forwarded from \
                 calls`"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`Error::Io`] if it fails."], maps)),
            [
                "7:1: [`Error::Io`] is what `subject` maps `load`'s errors into; replace the \
                 bullet with \"* [`load`]'s errors, as [`Error::Io`].\" under `Forwarded from \
                 calls`"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`] if it fails.", "[`load`]'s errors."],
                forwards
            )),
            [
                "7:1: [`load`] names a function rather than an error, and `Forwarded from calls` \
                 documents the errors that `subject` forwards from it; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`Error::Io`] if it fails.",
                    "[`load`]'s errors, as [`Error::Io`]."
                ],
                maps
            )),
            [
                "7:1: [`Error::Io`] is what `subject` maps `load`'s errors into, which \"* \
                 [`load`]'s errors, as [`Error::Io`].\" documents under `Forwarded from calls`; \
                 remove the bullet"
            ]
        );
    }

    #[test]
    fn a_second_head_for_a_mapped_call_without_a_call_bullet_is_reported_for_removal() {
        let heads = ["[`Error::A`] if a.", "[`Error::B`] if b."];
        let method_mapped = "    self.store.load().map_err(|e| if e.is_a() { Error::A } else { \
                             Error::B })?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&heads, &[], method_mapped)),
            [
                "7:1: [`Error::A`] is what `subject` maps `load`'s errors into; replace the \
                 bullet with \"* [`<type>::load`]'s errors.\" under `Forwarded from calls`, with \
                 the method's type or trait in place of `<type>`",
                "8:1: [`Error::B`] is what `subject` maps `load`'s errors into, which \"* \
                 [`<type>::load`]'s errors.\" documents under `Forwarded from calls`; remove the \
                 bullet, with the method's type or trait in place of `<type>`",
            ]
        );
        let path_mapped =
            "    load().map_err(|e| if e.is_a() { Error::A } else { Error::B })?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&heads, &[], path_mapped)),
            [
                "7:1: [`Error::A`] is what `subject` maps `load`'s errors into; replace the \
                 bullet with \"* [`load`]'s errors.\" under `Forwarded from calls`",
                "8:1: [`Error::B`] is what `subject` maps `load`'s errors into, which \"* \
                 [`load`]'s errors.\" documents under `Forwarded from calls`; remove the bullet",
            ]
        );
    }

    #[test]
    fn heads_for_a_mapped_or_forwarded_call_beside_its_call_bullet_are_reported() {
        let path_mapped = "    fetch_one().map_err(Error::Sql)?;\n    Ok(())";
        let sql_bullet = "[`fetch_one`]'s errors, as [`Error::Sql`].";
        assert_eq!(
            checked(&subject(
                &["[`Error::Sql`] if the query fails."],
                &[sql_bullet],
                path_mapped
            )),
            [
                "7:1: [`Error::Sql`] is what `subject` maps `fetch_one`'s errors into, which \"* \
                 [`fetch_one`]'s errors, as [`Error::Sql`].\" documents under `Forwarded from \
                 calls`; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[sql_bullet], path_mapped)),
            Vec::<String>::new()
        );
        let method_mapped = "    self.store.load().map_err(Error::Io)?;\n    Ok(())";
        let store_bullet = "[`Store::load`]'s errors, as [`Error::Io`].";
        assert_eq!(
            checked(&subject(
                &["[`Error::Io`] if it fails."],
                &[store_bullet],
                method_mapped
            )),
            [
                "7:1: [`Error::Io`] is what `subject` maps `load`'s errors into, which \"* \
                 [`Store::load`]'s errors, as [`Error::Io`].\" documents under `Forwarded from \
                 calls`; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`Error::Io`] if it fails.", store_bullet],
                method_mapped
            )),
            [
                "7:1: [`Error::Io`] is what `subject` maps `load`'s errors into, which \"* \
                 [`Store::load`]'s errors, as [`Error::Io`].\" documents under `Forwarded from \
                 calls`; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[store_bullet], method_mapped)),
            Vec::<String>::new()
        );
        let closure_mapped = "    load().map_err(|_| Error::Other)?;\n    Ok(())";
        let other_bullet = "[`load`]'s errors, as [`Error::Other`].";
        assert_eq!(
            checked(&subject(
                &["[`Error::Other`] if loading fails."],
                &[other_bullet],
                closure_mapped
            )),
            [
                "7:1: [`Error::Other`] is what `subject` maps `load`'s errors into, which \"* \
                 [`load`]'s errors, as [`Error::Other`].\" documents under `Forwarded from \
                 calls`; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[other_bullet], closure_mapped)),
            Vec::<String>::new()
        );
        let also_direct = "    if a {\n        return Err(Error::Other);\n    }\n    \
                           load().map_err(|_| Error::Other)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &["[`Error::Other`] if a."],
                &[other_bullet],
                also_direct
            )),
            Vec::<String>::new()
        );
        let forwarded = "    load()?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &["[`load`] if loading fails."],
                &["[`load`]'s errors."],
                forwarded
            )),
            [
                "7:1: [`load`] names a function rather than an error, and `Forwarded from calls` \
                 documents the errors that `subject` forwards from it; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(&["[`load`] if loading fails."], &[], forwarded)),
            [
                "7:1: [`load`] names a function whose errors `subject` forwards rather than an \
                 error; replace the bullet with \"* [`load`]'s errors.\" under `Forwarded from \
                 calls`"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`load`]'s errors."], forwarded)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn bullets_whose_as_clause_fits_no_mapping_are_reported_beside_a_fitting_one() {
        let forwarded = "    self.store.insert()?;\n    Ok(())";
        let plain = "[`Store::insert`]'s errors.";
        assert_eq!(
            checked(&subject(
                &[],
                &[plain, "[`Cache::insert`]'s errors, as [`Error::V`]."],
                forwarded
            )),
            [
                "8:1: \"[`Cache::insert`]'s errors, as [`Error::V`]\" documents nothing: \
                 `subject` forwards errors from `Cache::insert` without mapping them explicitly; \
                 remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(&[], &[plain], forwarded)),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`Store::insert`]'s errors, as [`Error::V`].",
                    "[`Cache::insert`]'s errors, as [`Error::W`]."
                ],
                forwarded
            )),
            [
                "7:1: `subject` forwards errors from `Store::insert` without mapping them \
                 explicitly, but its bullet says \", as [`Error::V`]\"; write \"* \
                 [`Store::insert`]'s errors.\"",
                "8:1: \"[`Cache::insert`]'s errors, as [`Error::W`]\" documents nothing: \
                 `subject` forwards errors from `Cache::insert` without mapping them explicitly; \
                 remove the bullet",
            ]
        );
        let both =
            "    self.store.insert()?;\n    self.cache.insert().map_err(Error::V)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &[],
                &[plain, "[`Cache::insert`]'s errors, as [`Error::W`]."],
                both
            )),
            [
                "8:1: \"[`Cache::insert`]'s errors, as [`Error::W`]\" documents nothing: \
                 `subject` forwards errors from `Cache::insert` without mapping them explicitly, \
                 and `subject` maps errors from `Cache::insert` into [`Error::V`]; remove the \
                 bullet"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[plain, "[`Cache::insert`]'s errors, as [`Error::V`]."],
                both
            )),
            Vec::<String>::new()
        );
        let direct = "    Err(Error::A)";
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a.", "[`Error::A`], as [`Other`], if a."],
                &[],
                direct
            )),
            [
                "8:1: \"[`Error::A`], as [`Other`]\" documents nothing: `subject` returns \
                 [`Error::A`] directly without converting it; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&subject(&["[`Error::A`] if a."], &[], direct)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn self_as_the_own_error_type_names_the_impls_self_type() {
        let source_text = |bullet: &str| {
            format!(
                "impl Error {{\n    /// Does things.\n    ///\n{}    fn subject() -> Result<(), \
                 Self> {{\n        load().map_err(Into::into)?;\n        Ok(())\n    }}\n}}\n",
                errors_doc("    ", &[], &[bullet])
            )
        };
        for bullet in [
            "[`load`]'s errors, as [`Error`].",
            "[`load`]'s errors, as [`Self`].",
            "[`load`]'s errors, as [`Error::Io`].",
        ] {
            assert_eq!(
                checked(&source_text(bullet)),
                Vec::<String>::new(),
                "{bullet}"
            );
        }
        assert_eq!(
            checked(&source_text("[`load`]'s errors.")),
            [
                "8:5: `subject` converts errors from `load` into [`Error`], but its bullet has no \
                 `as` clause; write \"* [`load`]'s errors, as [`Error`].\""
            ]
        );
    }

    #[test]
    fn call_bullets_naming_a_let_closure_are_told_to_document_its_calls() {
        let body = "    let attempt = || load();\n    attempt()?;\n    Ok(())";
        let missing_load = "10:14: `subject` forwards errors from `load`, but `Forwarded from \
                            calls` has no bullet for it; add \"* [`load`]'s errors.\"";
        assert_eq!(
            checked(&subject(&[], &["`attempt`'s errors."], body)),
            [
                "7:1: \"`attempt`'s errors\" names a closure, which is never a callee; document \
                 the calls whose errors `attempt` returns, which `subject` forwards",
                missing_load,
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`attempt`]'s errors."], body)),
            [
                "7:1: \"[`attempt`]'s errors\" names a closure, which is never a callee; document \
                 the calls whose errors `attempt` returns, which `subject` forwards",
                missing_load,
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`load`]'s errors."], body)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn messages_quote_code_span_bullets_as_written() {
        let source_text = |direct: &[&str], calls: &[&str], body: &str| {
            format!(
                "/// Runs.\n///\n{}fn subject(callback: impl Fn() -> Result<(), E>) -> Result<(), \
                 E> {{\n{body}\n}}\n",
                errors_doc("", direct, calls)
            )
        };
        let calls_back = "    callback()?;\n    Ok(())";
        assert_eq!(
            checked(&source_text(
                &[],
                &["`callback`'s errors.", "`callback`'s errors."],
                calls_back
            )),
            [
                "8:1: \"`callback`'s errors\" is another bullet for `callback`, which takes one \
                 bullet; remove it, and document its errors with \"* `callback`'s errors.\""
            ]
        );
        assert_eq!(
            checked(&source_text(&["`callback`'s errors."], &[], calls_back)),
            [
                "7:1: \"`callback`'s errors\" documents a forwarded call; move it to `Forwarded \
                 from calls`"
            ]
        );
        assert_eq!(
            checked(&source_text(
                &[],
                &["`callback`'s errors."],
                "    Err(E::A)"
            )),
            [
                "7:1: \"`callback`'s errors\" names a function whose errors `subject` never \
                 forwards",
                "9:5: `subject` returns [`E::A`] directly, but `Returned directly` has no bullet \
                 for it; add \"* [`E::A`] if ...\"",
            ]
        );
        assert_eq!(
            checked(&source_text(
                &[],
                &[
                    "Forwards `callback`'s return values on failure.",
                    "`callback`' errors."
                ],
                calls_back
            )),
            [
                "7:1: this bullet names no function; write \"* `callback`'s errors.\"",
                "8:1: write \"* `callback`'s errors.\", followed by \", as [`E::V`]\" if the \
                 errors are mapped explicitly",
            ]
        );
    }

    #[test]
    fn closure_values_passed_to_a_call_keep_their_error_adaptor() {
        let mapped = "    retry(|| std::fs::read(p).map_err(Error::Io))?;\n    Ok(())";
        let retry = "[`retry`]'s errors.";
        let read = "[`std::fs::read`]'s errors, as [`Error::Io`].";
        let missing_retry = "9:50: `subject` forwards errors from `retry`, but `Forwarded from \
                             calls` has no bullet for it; add \"* [`retry`]'s errors.\"";
        let missing_read = "9:50: `subject` maps errors from `std::fs::read` into [`Error::Io`], \
                            but `Forwarded from calls` has no bullet for it; add \"* \
                            [`std::fs::read`]'s errors, as [`Error::Io`].\"";
        assert_eq!(
            checked(&subject(&[], &[retry, read], mapped)),
            Vec::<String>::new()
        );
        assert_eq!(checked(&subject(&[], &[read], mapped)), [missing_retry]);
        assert_eq!(checked(&subject(&[], &[retry], mapped)), [missing_read]);
        assert_eq!(
            checked(&subject(
                &[],
                &["[`retry`]'s errors, as [`Error::Io`].", read],
                mapped
            )),
            [
                "7:1: `subject` forwards errors from `retry` without mapping them explicitly, but \
                 its bullet says \", as [`Error::Io`]\"; write \"* [`retry`]'s errors.\""
            ]
        );
        let converted = "    retry(|| std::fs::read(p).map_err(Error::from))?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &[],
                &[retry, "[`std::fs::read`]'s errors, as [`Error`]."],
                converted
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[retry, "[`std::fs::read`]'s errors."],
                converted
            )),
            [
                "8:1: `subject` converts errors from `std::fs::read` into [`Error`], but its \
                 bullet has no `as` clause; write \"* [`std::fs::read`]'s errors, as [`Error`].\""
            ]
        );
    }

    #[test]
    fn prose_and_condition_links_document_no_call() {
        let source_text = |direct: &[&str], calls: &[&str]| {
            subject(
                direct,
                calls,
                "    match requirement.ensure_met(state) {\n        Err(error) => \
                 Err(error.into()),\n        Ok(()) => Ok(()),\n    }",
            )
            .replace("Result<(), Error>", "Result<(), CacheError>")
            .replace(
                "/// # Errors\n",
                "/// # Errors\n///\n/// See [`ensure_met`].\n",
            )
        };
        assert_eq!(
            checked(&source_text(
                &[
                    "[`CacheError::StaleState`] if:\n///   * the job is terminal (see \
                     [`StateRequirement::ensure_met`])."
                ],
                &[]
            )),
            [
                "9:1: [`CacheError::StaleState`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`",
                "12:23: `subject` converts errors from `ensure_met` into [`CacheError`], but \
                 `Forwarded from calls` has no bullet for it; add \"* [`<type>::ensure_met`]'s \
                 errors, as [`CacheError`].\", with the method's type or trait in place of \
                 `<type>`",
            ]
        );
        assert_eq!(
            checked(&source_text(
                &[],
                &["[`StateRequirement::ensure_met`]'s errors, as [`CacheError`]."]
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn variants_of_a_from_conversion_target_are_stale() {
        let body = "    s.parse::<Token>().map_err(ProtocolError::from)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &["[`ProtocolError::InvalidToken`] if the token is invalid."],
                &["[`str::parse`]'s errors."],
                body
            )),
            [
                "7:1: [`ProtocolError::InvalidToken`] is documented under `Returned directly`, \
                 but `subject` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`",
                "11:1: `subject` converts errors from `str::parse` into [`ProtocolError`], but \
                 its bullet has no `as` clause; write \"* [`str::parse`]'s errors, as \
                 [`ProtocolError`].\"",
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`str::parse`]'s errors, as [`ProtocolError`]."],
                body
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn one_bullet_for_the_mapped_errors_of_several_calls_gets_one_finding() {
        let body = "    let io_error = |source| Error::Io { source };\n    let entries = \
                    read_dir(d).map_err(io_error)?;\n    \
                    entries.file_type().map_err(io_error)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&["[`Error::Io`] if reading fails."], &[], body)),
            [
                "7:1: [`Error::Io`] is what `subject` maps the errors of `read_dir` and \
                 `file_type` into; replace the bullet with \"* [`read_dir`]'s errors, as \
                 [`Error::Io`].\" and \"* [`<type>::file_type`]'s errors, as [`Error::Io`].\" \
                 under `Forwarded from calls`, with the method's type or trait in place of \
                 `<type>`"
            ]
        );
    }

    #[test]
    fn mapped_errors_are_named_by_the_mapper_before_a_from_conversion() {
        let source_text = format!(
            "enum Error {{ Protocol(ProtocolError) }}\nimpl From<ProtocolError> for Error {{\n    \
             fn from(error: ProtocolError) -> Self {{ Self::Protocol(error) }}\n}}\n{}",
            subject(
                &[],
                &[],
                "    load().map_err(|_| ProtocolError::Malformed)?;\n    Ok(())"
            )
        );
        assert_eq!(
            checked(&source_text),
            [
                "9:49: `subject` maps errors from `load` into [`ProtocolError::Malformed`], but \
                 `Forwarded from calls` has no bullet for it; add \"* [`load`]'s errors, as \
                 [`ProtocolError::Malformed`].\""
            ]
        );
        for target in ["ProtocolError::Malformed", "Error::Protocol"] {
            let bullet = format!("[`load`]'s errors, as [`{target}`].");
            assert_eq!(
                checked(&source_text.replace("/// # Errors\n", &errors_doc("", &[], &[&bullet]))),
                Vec::<String>::new(),
                "`{target}`"
            );
        }
    }

    #[test]
    fn section_format_findings_have_their_messages() {
        let source_text = |doc: &str| {
            format!(
                "/// Does things.\n///\n/// # Errors\n///\n{doc}fn subject() -> Result<(), Error> \
                 {{\n    load()?;\n    Err(Error::A)\n}}\n"
            )
        };
        assert_eq!(
            checked(&source_text(
                "/// Returns an error if:\n///\n/// * [`Error::A`] if a.\n///\n/// ## Forwarded \
                 from calls\n///\n/// * [`load`]'s errors.\n///\n/// ### Returned \
                 directly\n///\n/// * [`Error::A`] if a.\n///\n/// ## Forwarded from \
                 Values\n///\n/// ## Forwarded from values\n///\n/// ## Notes\n///\n/// * \
                 [`Error::B`] if b.\n"
            )),
            [
                "7:1: this bullet is outside the subsections and documents nothing; move it to \
                 `## Returned directly` or `## Forwarded from calls`",
                "13:1: write `### Returned directly` one level below the `Errors` header, as `## \
                 Returned directly`",
                "13:1: the subsections go in the order `## Returned directly`, `## Forwarded from \
                 calls`, `## Forwarded from values`; move `## Returned directly` up",
                "17:1: `Forwarded from Values` isn't an `# Errors` subsection; write the heading \
                 as `## Forwarded from values`",
                "17:1: `## Forwarded from values` documents nothing; add its bullets or remove \
                 the subsection",
                "19:1: the section has a second `## Forwarded from values` subsection; merge them",
                "19:1: `## Forwarded from values` documents nothing; add its bullets or remove \
                 the subsection",
                "21:1: `Notes` isn't an `# Errors` subsection, and its content documents nothing; \
                 use `## Returned directly`, `## Forwarded from calls` or `## Forwarded from \
                 values`",
            ]
        );
        assert_eq!(
            checked(&source_text(
                "/// ## Returned directly\n///\n/// * [`Error::A`], as [..], if a.\n///\n/// ## \
                 Forwarded from calls\n///\n/// * [`load`] and [`save`]'s errors.\n"
            )),
            [
                "7:1: name each `as` target with an intra-doc link, such as \", as \
                 [`Error::Sql`]\"",
                "11:1: a bullet documents one call; write a bullet for each of [`load`] and \
                 [`save`]",
            ]
        );
        assert_eq!(
            checked(&source_text(
                "/// ## Returned directly\n///\n/// * [`Error::A`] if a.\n/// * The error if \
                 x.\n/// * [`Error`] converted from [`X::V`] if y.\n///\n/// ## Forwarded from \
                 calls\n///\n/// * [`load`]'s errors.\n"
            )),
            [
                "8:1: start the bullet with a link to the error it documents, such as \"* \
                 [`Error::NotFound`] if ...\""
            ]
        );
    }

    #[test]
    fn empty_values_subsection_is_told_to_stay_only_beside_an_own_depth_opaque_site() {
        let source_text = |body: &str| {
            format!(
                "/// Does things.\n///\n/// # Errors\n///\n/// ## Forwarded from calls\n///\n/// \
                 * [`load`]'s errors.\n///\n/// ## Forwarded from values\nfn subject(r: \
                 Result<(), Error>) -> Result<(), Error> {{\n    load()?;\n{body}    Ok(())\n}}\n"
            )
        };
        assert_eq!(
            checked(&source_text("    r?;\n")),
            [
                "9:1: `## Forwarded from values` documents nothing; describe the errors of the \
                 values that `subject` forwards"
            ]
        );
        assert_eq!(
            checked(&source_text("    let f = move || r;\n")),
            [
                "9:1: `## Forwarded from values` documents nothing; add its bullets or remove the \
                 subsection"
            ]
        );
    }

    #[test]
    fn errors_a_helper_builds_are_direct_and_each_needs_a_bullet() {
        let source_text = |direct: &[&str]| {
            format!(
                "{}fn invalid(row: &Row) -> Error {{\n    if large(row) {{\n        return \
                 Error::PayloadRejected;\n    }}\n    Error::Timeout\n}}\n",
                subject(
                    direct,
                    &[],
                    "    if bad(row) {\n        return Err(invalid(row));\n    }\n    Ok(())"
                )
            )
        };
        let payload_rejected = "[`Error::PayloadRejected`] if the payload is too large.";
        let timeout = "[`Error::Timeout`] if the insertion times out.";
        assert_eq!(
            checked(&source_text(&[payload_rejected])),
            [
                "10:16: `subject` returns [`Error::Timeout`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`Error::Timeout`] if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(&[payload_rejected, timeout])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn errors_a_helper_maps_a_bound_error_into_are_documented_by_its_call() {
        let source_text = |direct: &[&str], calls: &[&str]| {
            format!(
                "{}fn classify(error: E) -> Error {{\n    if large(&error) {{\n        return \
                 Error::PayloadRejected;\n    }}\n    Error::Timeout\n}}\n",
                subject(
                    direct,
                    calls,
                    "    match insert() {\n        Ok(()) => Ok(()),\n        Err(e) => \
                     Err(classify(e)),\n    }"
                )
            )
        };
        let payload_rejected = "[`Error::PayloadRejected`] if the payload is too large.";
        assert_eq!(
            checked(&source_text(&[payload_rejected], &[])),
            [
                "7:1: [`Error::PayloadRejected`] is what `subject` maps `insert`'s errors into; \
                 replace the bullet with \"* [`insert`]'s errors.\" under `Forwarded from calls`"
            ]
        );
        assert_eq!(
            checked(&source_text(&[], &["[`insert`]'s errors."])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn helpers_passing_on_a_forwarded_error_are_covered_by_its_bullet() {
        let source_text = |direct: &[&str], calls: &[&str]| {
            format!(
                "{}fn classify(error: Error) -> Error {{\n    let Error::Sql(error) = error else \
                 {{\n        return error;\n    }};\n    if large(&error) {{\n        return \
                 Error::PayloadRejected(error);\n    }}\n    Error::Sql(error)\n}}\n",
                subject(
                    direct,
                    calls,
                    "    match insert() {\n        Ok(()) => Ok(()),\n        Err(e) => \
                     Err(classify(e)),\n    }"
                )
            )
        };
        let payload_rejected = "[`Error::PayloadRejected`] if the payload is too large.";
        let insert = "[`insert`]'s errors.";
        assert_eq!(
            checked(&source_text(&[payload_rejected], &[insert])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[payload_rejected], &[])),
            [
                "9:11: `subject` forwards errors from `insert`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`insert`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&source_text(&[], &[insert])),
            [
                "11:19: `subject` returns [`Error::PayloadRejected`] directly, but `Returned \
                 directly` has no bullet for it; add \"* [`Error::PayloadRejected`] if ...\""
            ]
        );
    }

    #[test]
    fn stale_direct_bullet_and_its_satisfied_twin() {
        let direct = ["[`Error::Conflict`] if the key exists."];
        assert_eq!(
            checked(&subject(&direct, &[], "    Ok(())")),
            [
                "7:1: [`Error::Conflict`] is documented under `Returned directly`, but `subject` \
                 never returns it directly; remove the bullet, or document the call that returns \
                 it under `Forwarded from calls`"
            ]
        );
        let body = "    if exists { return Err(Error::Conflict); }\n    Ok(())";
        assert_eq!(checked(&subject(&direct, &[], body)), Vec::<String>::new());
    }

    #[test]
    fn stale_call_bullet_and_its_satisfied_twin() {
        let calls = ["[`Self::plan_events`]'s errors."];
        let stale = [
            "7:1: \"[`Self::plan_events`]'s errors\" names a function whose errors `subject` \
             never forwards",
        ];
        assert_eq!(checked(&subject(&[], &calls, "    Ok(())")), stale);
        let body = "    if let Some(events) = self.plan_events() {}\n    Ok(())";
        assert_eq!(checked(&subject(&[], &calls, body)), stale);
        let body = "    let events = self.plan_events()?;\n    Ok(())";
        assert_eq!(checked(&subject(&[], &calls, body)), Vec::<String>::new());
    }

    #[test]
    fn macros_whose_result_leaves_the_fn_are_callees() {
        let forwarded = "    write!(f, \"x\")?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], forwarded)),
            [
                "5:19: `subject` forwards errors from `write!`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`write!`]'s errors.\""
            ]
        );
        assert_eq!(
            mismatch("[`write!`]'s errors.", forwarded),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch("[`write`]'s errors.", forwarded),
            [
                "7:1: \"[`write`]'s errors\" names a function whose errors `subject` never \
                 forwards",
                "9:19: `subject` forwards errors from `write!`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`write!`]'s errors.\""
            ]
        );
        let fn_call = "    write(f)?;\n    Ok(())";
        assert_eq!(
            mismatch("[`write!`]'s errors.", fn_call),
            [
                "7:1: \"[`write!`]'s errors\" names a function whose errors `subject` never \
                 forwards",
                "9:13: `subject` forwards errors from `write`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`write`]'s errors.\""
            ]
        );
        let tail = "    writeln!(out, \"x\")";
        assert_eq!(
            checked(&subject(&[], &[], tail)),
            [
                "5:5: `subject` forwards errors from `writeln!`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`writeln!`]'s errors.\""
            ]
        );
        assert_eq!(
            mismatch("[`writeln!`]'s errors.", tail),
            Vec::<String>::new()
        );
        let path_macro = "    tokio::task::yield_now!()?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], path_macro)),
            [
                "5:30: `subject` forwards errors from `tokio::task::yield_now!`, but `Forwarded \
                 from calls` has no bullet for it; add \"* [`tokio::task::yield_now!`]'s errors.\""
            ]
        );
        assert_eq!(
            mismatch("[`tokio::task::yield_now!`]'s errors.", path_macro),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch("[`emit!`]'s errors.", "    Ok(())"),
            [
                "7:1: \"[`emit!`]'s errors\" names a function whose errors `subject` never \
                 forwards"
            ]
        );
    }

    #[test]
    fn macro_callees_take_as_clauses_like_fn_callees() {
        let mapped = "    write!(f, \"x\").map_err(Error::Fmt)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], mapped)),
            [
                "5:39: `subject` maps errors from `write!` into [`Error::Fmt`], but `Forwarded \
                 from calls` has no bullet for it; add \"* [`write!`]'s errors, as \
                 [`Error::Fmt`].\""
            ]
        );
        assert_eq!(
            mismatch("[`write!`]'s errors, as [`Error::Fmt`].", mapped),
            Vec::<String>::new()
        );
        assert_eq!(
            mismatch("[`write!`]'s errors.", mapped),
            [
                "7:1: `subject` maps errors from `write!` into [`Error::Fmt`], but its bullet has \
                 no `as` clause; write \"* [`write!`]'s errors, as [`Error::Fmt`].\""
            ]
        );
        let implicit = "    write!(f, \"x\")?;\n    Ok(())";
        assert_eq!(
            mismatch("[`write!`]'s errors, as [`Error::Fmt`].", implicit),
            [
                "7:1: `subject` forwards errors from `write!` without mapping them explicitly, \
                 but its bullet says \", as [`Error::Fmt`]\"; write \"* [`write!`]'s errors.\""
            ]
        );
        let context = "    write!(f, \"x\").context(\"c\")?;\n    Ok(())";
        let anyhow_fn = |bullet: &str| {
            checked(
                &subject(&[], &[bullet], context)
                    .replace("Result<(), Error>", "anyhow::Result<()>"),
            )
        };
        assert_eq!(anyhow_fn("[`write!`]'s errors."), Vec::<String>::new());
        assert_eq!(
            mismatch("[`write!`]'s errors, as [`anyhow::Error`].", context),
            Vec::<String>::new()
        );
    }

    #[test]
    fn malformed_bullets_that_name_a_callee_document_it() {
        let source_text = subject(
            &["[`Error::A`] or [`Error::B`] if it fails."],
            &[
                "Forwards [`sqlx::Error`] on DB failure.",
                "Forward [`a`]'s return values on failure.",
                "[`b`]' errors.",
            ],
            "    a()?;\n    b()?;\n    Err(Error::B)",
        )
        .replace(
            "fn subject",
            "///\n/// # Errors\n///\n/// * [`Error::C`] if c.\nfn subject",
        );
        assert_eq!(
            checked(&source_text),
            [
                "7:1: a bullet documents one error; write a bullet for each of [`Error::A`] and \
                 [`Error::B`]",
                "11:1: this bullet names no function; write \"* [`path::to::func`]'s errors.\"",
                "12:1: this bullet names no function; write \"* [`path::to::func`]'s errors.\"",
                "13:1: write \"* [`b`]'s errors.\", followed by \", as [`E::V`]\" if the errors \
                 are mapped explicitly",
                "15:1: the docstring has a second `# Errors` section at the same level; merge them",
                "19:8: `subject` forwards errors from `a`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`a`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn only_bullets_of_the_own_error_type_are_never_stale() {
        assert_eq!(
            checked(&subject(
                &["[`Error`] if the DB is corrupted."],
                &[],
                "    Ok(())"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &["[`tokio::task::JoinError`] if the task panics."],
                &[],
                "    handle.await?;\n    Ok(())"
            )),
            [
                "7:1: [`tokio::task::JoinError`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, document the call that \
                 returns it under `Forwarded from calls`, or, if a value that `subject` forwards \
                 carries it, move the bullet under `Forwarded from values`"
            ]
        );
    }

    #[test]
    fn calls_of_a_differently_qualified_fn_are_missing_and_stale() {
        let body = "    Storage::load()?;\n    Ok(())";
        let calls = ["[`Cache::load`]'s errors."];
        assert_eq!(
            checked(&subject(&[], &calls, body)),
            [
                "7:1: \"[`Cache::load`]'s errors\" names a function whose errors `subject` never \
                 forwards; if it documents a call that `subject` spells differently, write \
                 [`Storage::load`]",
                "9:20: `subject` forwards errors from `Storage::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
        let source_text = format!("use config::Cache;\n{}", subject(&[], &calls, body));
        assert_eq!(checked(&source_text), Vec::<String>::new());
    }

    #[test]
    fn findings_are_anchored_to_the_whole_fn_and_its_header() {
        let source_text = subject(&[], &[], "    load()?;\n    Ok(())");
        let test_module_cache = TestModuleCache::default();
        let context = FileContext::new(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            &source_text,
            Width::DEFAULT,
            &test_module_cache,
        );
        let diagnostics = Checker::new(false).check(&context);
        let spans: Vec<_> = diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.anchor(), diagnostic.fn_header()))
            .collect();
        let span = (
            LineSpan::new(1, 7).expect("valid span"),
            LineSpan::new(1, 4),
        );
        assert_eq!(spans, [span, span]);
    }

    #[test]
    fn opaque_sites_keep_no_call_bullets() {
        let calls = [
            "[`mentioned`]'s errors.",
            "[`Client::spawned_elsewhere`]'s errors.",
            "[`never_called`]'s errors.",
        ];
        let other_fn = "fn other(client: Client) {\n    spawn(async move { \
                        client.spawned_elsewhere().await });\n}\nfn never_called() {}\n";
        let opaque = format!(
            "{}{other_fn}",
            subject(
                &[],
                &calls,
                "    self.handle = spawn(mentioned());\n    self.handle.await??;\n    Ok(())"
            )
        );
        let stale = |line: usize, callee: &str| {
            format!(
                "{line}:1: \"[`{callee}`]'s errors\" names a function whose errors `subject` \
                 never forwards from a call; remove the bullet, or, if a value that `subject` \
                 forwards carries them, move the bullet under `Forwarded from values`"
            )
        };
        assert_eq!(
            checked(&opaque),
            [
                stale(7, "mentioned"),
                stale(8, "Client::spawned_elsewhere"),
                stale(9, "never_called"),
            ]
        );

        let calls = [
            "[`race`]'s errors.",
            "[`Client::spawned_elsewhere`]'s errors.",
        ];
        let tuple_binding = format!(
            "{}{other_fn}",
            subject(
                &[],
                &calls,
                "    let (commit, cancel) = race();\n    assert_eq!(commit?, 1);\n    Ok(())"
            )
        );
        assert_eq!(
            checked(&tuple_binding),
            [stale(7, "race"), stale(8, "Client::spawned_elsewhere")]
        );

        let attributed = format!(
            "{}{other_fn}",
            subject(
                &[],
                &["[`load`]'s errors.", calls[1]],
                "    load()?;\n    Ok(())"
            )
        );
        assert_eq!(
            checked(&attributed),
            [
                "8:1: \"[`Client::spawned_elsewhere`]'s errors\" names a function whose errors \
                 `subject` never forwards"
            ]
        );
    }

    #[test]
    fn opaque_errors_leave_the_stale_direct_check_on() {
        for body in [
            "    handle.await?;\n    Ok(())",
            "    x.map_err(to_status)?;\n    Ok(())",
            "    Err(e.into())",
            "    Listener::spawn(a, f).await?;\n    Ok(())",
            "    Err(self.err.clone())",
        ] {
            assert_eq!(
                checked(&subject(&["[`Error::A`] if a."], &[], body)),
                [
                    "7:1: [`Error::A`] is documented under `Returned directly`, but `subject` \
                     never returns it directly; remove the bullet, document the call that returns \
                     it under `Forwarded from calls`, or, if a value that `subject` forwards \
                     carries it, move the bullet under `Forwarded from values`"
                ],
                "`{body}`"
            );
        }
    }

    #[test]
    fn unresolved_mappers_still_need_their_call_bullet() {
        let body = "    send().map_err(to_status)?;\n    Ok(())";
        let stale_direct = "7:1: [`Error::A`] is documented under `Returned directly`, but \
                            `subject` never returns it directly; remove the bullet, or document \
                            the call that returns it under `Forwarded from calls`";
        assert_eq!(
            checked(&subject(&["[`Error::A`] if a."], &[], body)),
            [
                stale_direct.to_owned(),
                "9:30: `subject` maps errors from `send` with `to_status`, which `errors-doc` \
                 can't resolve, but `Forwarded from calls` has no bullet for it; add \"* \
                 [`send`]'s errors, as [..].\", naming what the errors become in place of `[..]`"
                    .to_owned(),
            ]
        );
        assert_eq!(
            checked(&subject(&[], &["[`send`]'s errors, as [`Status`]."], body)),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &["[`send`]'s errors, as [`Status`]."],
                body
            )),
            [stale_direct]
        );
    }

    #[test]
    fn forwarded_from_values_documents_nothing_for_the_reverse_checks() {
        let body = "    let (indexed, uploaded) = tokio::join!(indexer, uploader);\n    \
                    indexed??;\n    uploaded??;\n    Ok(())";
        let under_values = subject(&[], &[], body).replace(
            "fn subject",
            "///\n/// ## Forwarded from values\n///\n/// * The indexer's errors, as \
             [`tokio::task::JoinError`].\n/// * The uploader's errors, from [`upload`].\nfn \
             subject",
        );
        assert_eq!(checked(&under_values), Vec::<String>::new());
        assert_eq!(
            checked(&subject(
                &["[`tokio::task::JoinError`] if a task panics."],
                &["[`upload`]'s errors."],
                body
            )),
            [
                "7:1: [`tokio::task::JoinError`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, document the call that \
                 returns it under `Forwarded from calls`, or, if a value that `subject` forwards \
                 carries it, move the bullet under `Forwarded from values`",
                "11:1: \"[`upload`]'s errors\" names a function whose errors `subject` never \
                 forwards from a call; remove the bullet, or, if a value that `subject` forwards \
                 carries them, move the bullet under `Forwarded from values`",
            ]
        );
    }

    #[test]
    fn each_obligation_is_reported_once() {
        let body = "    load()?;\n    load()?;\n    Ok(())";
        assert_eq!(checked(&subject(&[], &[], body)).len(), 1);
    }

    #[test]
    fn fns_without_an_errors_section_or_result_are_not_checked() {
        let source_text = "/// No section.\nfn a() -> Result<(), E> { load()?; Ok(()) }\n/// # \
                           Errors\n///\n/// ## Returned directly\n///\n/// * [`E::X`] if x.\nfn \
                           b() -> Option<()> { None }\n";
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn closures_passed_to_a_call_need_the_call_and_the_closure_errors() {
        let body = "    decode_frame(buffer, |reader| {\n        if x { return \
                    Err(Error::A.into()); }\n        Ok(1)\n    })";
        let missing_call = |line: usize| {
            format!(
                "{line}:5: `subject` forwards errors from `decode_frame`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`decode_frame`]'s errors.\""
            )
        };
        let missing_error = |line: usize| {
            format!(
                "{line}:23: `subject` returns [`Error::A`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Error::A`] if ...\""
            )
        };
        assert_eq!(
            checked(&subject(&[], &[], body)),
            [missing_call(5), missing_error(6)]
        );
        assert_eq!(
            checked(&subject(&[], &["[`decode_frame`]'s errors."], body)),
            [missing_error(10)]
        );
        assert_eq!(
            checked(&subject(&["[`Error::A`] if the frame is bad."], &[], body)),
            [missing_call(9)]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if the frame is bad."],
                &["[`decode_frame`]'s errors."],
                body
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if the frame is bad."],
                &["[`decode_frame`]'s errors, as [`Error::B`]."],
                body
            )),
            [
                "11:1: `subject` forwards errors from `decode_frame` without mapping them \
                 explicitly, but its bullet says \", as [`Error::B`]\"; write \"* \
                 [`decode_frame`]'s errors.\""
            ]
        );
    }

    #[test]
    fn bullets_for_nested_calls_and_passed_parameters_are_accepted_but_not_required() {
        let calls = [
            "[`Store::register`]'s errors.",
            "[`Self::spawn_body`]'s errors.",
        ];
        let nested = "    let body = async move { store.register().await?; Ok(()) };\n    \
                      tokio::spawn(body);\n    self.spawn_body().await";
        assert_eq!(checked(&subject(&[], &calls, nested)), Vec::<String>::new());
        assert_eq!(
            checked(&subject(&[], &calls[1..], nested)),
            Vec::<String>::new()
        );

        let callable_param = |calls: &[&str], body: &str| {
            format!(
                "/// Runs.\n///\n{}fn subject(body: impl Future<Output = Result<(), E>>, decode: \
                 impl FnOnce() -> Result<(), E>) -> Result<(), E> {{\n{body}\n}}\n",
                errors_doc("", &[], calls)
            )
        };
        assert_eq!(
            checked(&callable_param(
                &["`body`'s errors."],
                "    let handle = tracker.spawn(body);\n    Ok(())"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&callable_param(&[], "    decode()?;\n    Ok(())")),
            [
                "5:13: `subject` forwards errors from `decode`, but `Forwarded from calls` has no \
                 bullet for it; add \"* `decode`'s errors.\""
            ]
        );
    }

    #[test]
    fn unnamed_call_naming_a_parameter_is_told_to_forward_it() {
        let source_text = format!(
            "/// Decodes.\n///\n{}fn subject(decode: impl FnOnce() -> Result<(), E>) -> \
             Result<(), E> {{\n    match decode() {{ Ok(()) => Ok(()), Err(E::Invalid(e)) => \
             Err(e) }}\n}}\n",
            errors_doc("", &[], &["The error of an invalid frame from `decode`."])
        );
        assert_eq!(
            checked(&source_text),
            ["7:1: this bullet names no function; write \"* `decode`'s errors.\""]
        );
    }

    #[test]
    fn code_span_callees_that_name_no_parameter_are_told_to_link_the_function() {
        let source_text = format!(
            "/// Loads.\n///\n{}fn subject(decode: impl FnOnce() -> Result<(), E>) -> Result<(), \
             E> {{\n    load()?;\n    decode()\n}}\n",
            errors_doc("", &[], &["`decode`'s errors.", "`load`'s errors."])
        );
        assert_eq!(
            checked(&source_text),
            [
                "8:1: a code span names a parameter, but `subject` has no parameter `load`; link \
                 the function, as \"* [`load`]'s errors.\""
            ]
        );
    }

    #[test]
    fn wrong_query_builder_qualifiers_are_missing_and_stale() {
        let body = "    sqlx::query_scalar(SQL).bind(id).fetch_one(&pool).await?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &[],
                &["[`sqlx::query::Query::fetch_one`]'s errors."],
                body
            )),
            [
                "7:1: \"[`sqlx::query::Query::fetch_one`]'s errors\" names a function whose \
                 errors `subject` never forwards; if it documents a call that `subject` spells \
                 differently, write [`QueryScalar::fetch_one`]",
                "9:60: `subject` forwards errors from `QueryScalar::fetch_one`, but `Forwarded \
                 from calls` has no bullet for it; add \"* [`QueryScalar::fetch_one`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`sqlx::query::QueryScalar::fetch_one`]'s errors."],
                body
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn call_bullets_naming_a_type_get_a_format_finding() {
        assert_eq!(
            checked(&subject(
                &[],
                &["[`tokio::task::JoinHandle`]'s errors."],
                "    handle.await?;\n    Ok(())"
            )),
            [
                "7:1: \"[`tokio::task::JoinHandle`]'s errors\" names a type, not a function; name \
                 the function whose errors are forwarded, or write \"* \
                 [`tokio::task::JoinHandle`] if ...\" under `## Returned directly` for an error \
                 the fn returns"
            ]
        );
    }

    #[test]
    fn sections_without_subsections_get_one_section_finding() {
        let intro_and_bullets =
            "/// Loads.\n///\n/// # Errors\n///\n/// Returns an error if:\n///\n/// * [`E::A`] if \
             a.\n/// * Forwards [`load`]'s return values on failure.\nfn subject() -> Result<(), \
             E> {\n    if a {\n        return Err(E::A);\n    }\n    load()?;\n    Ok(())\n}\n";
        assert_eq!(
            all_findings(intro_and_bullets),
            [
                "5:1: `subject` can fail, but its `# Errors` section has no subsection; document \
                 its errors under `## Returned directly` and `## Forwarded from calls`",
                "7:1: this bullet is outside the subsections and documents nothing; move it to \
                 `## Returned directly` or `## Forwarded from calls`",
                "8:1: this bullet is outside the subsections and documents nothing; move it to \
                 `## Returned directly` or `## Forwarded from calls`",
                "11:16: `subject` returns [`E::A`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`E::A`] if ...\"",
                "13:11: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\""
            ]
        );
        let bullets_only =
            "/// Loads.\n///\n/// # Errors\n///\n/// * Forwards [`store`]'s return values on \
             failure.\nfn subject() -> Result<(), E> {\n    store()?;\n    Ok(())\n}\n";
        assert_eq!(
            all_findings(bullets_only),
            [
                "5:1: `subject` can fail, but its `# Errors` section has no subsection; document \
                 its errors under `## Returned directly` and `## Forwarded from calls`",
                "5:1: this bullet is outside the subsections and documents nothing; move it to \
                 `## Returned directly` or `## Forwarded from calls`",
                "7:12: `subject` forwards errors from `store`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`store`]'s errors.\""
            ]
        );
        let infallible = "/// Beats.\n///\n/// # Errors\n///\n/// This method does not currently \
                          return an error.\nasync fn subject(&self) -> Result<(), Error> {\n    \
                          self.registry.update().await;\n    Ok(())\n}\n";
        assert_eq!(all_findings(infallible), Vec::<String>::new());
        let fallible = infallible.replace("self.registry.update().await;", "load()?;");
        assert_eq!(
            all_findings(&fallible),
            [
                "5:1: `subject` can fail, but its `# Errors` section has no subsection; document \
                 its errors under `## Returned directly` and `## Forwarded from calls`",
                "7:11: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\"",
            ]
        );
        let opaque_only =
            "/// Forwards.\n///\n/// # Errors\n///\n/// Forwards errors that are received as \
             values.\nfn subject(r: Result<(), E>) -> Result<(), E> {\n    r?;\n    Ok(())\n}\n";
        let values_finding = "5:1: `subject` can fail, but its `# Errors` section has no \
                              subsection; document the errors of the values it forwards under `## \
                              Forwarded from values`";
        assert_eq!(all_findings(opaque_only), [values_finding]);
        let awaited_block =
            opaque_only.replace("    r?;\n    Ok(())", "    async { r?; Ok(()) }.await");
        assert_eq!(all_findings(&awaited_block), [values_finding]);
        let ok_callable = opaque_only.replace(
            "fn subject(r: Result<(), E>) -> Result<(), E> {\n    r?;\n    Ok(())",
            "fn subject(o: Option<u32>) -> Result<u32, E> {\n    o.map_or_else(|| Ok(0), Ok)",
        );
        assert_eq!(all_findings(&ok_callable), Vec::<String>::new());
        let returned_deref = "/// Returns.\n///\n/// # Errors\n///\n/// Returns what it \
                              holds.\nfn subject(s: S) -> Result<(), E> {\n    *s.boxed\n}\n";
        assert_eq!(all_findings(returned_deref), [values_finding]);
        let nested_only = opaque_only.replace(
            "fn subject(r: Result<(), E>) -> Result<(), E> {\n    r?;\n    Ok(())",
            "fn subject(c: Cursor) -> Result<impl Iterator<Item = Result<u32, E>>, E> {\n    \
             Ok(c.map(|r| {\n        r?;\n        Ok(1)\n    }))",
        );
        assert_eq!(all_findings(&nested_only), Vec::<String>::new());
        let literal = "/// Does things.\n///\n/// # Errors\n///\n/// Fails with a unit error if \
                       `a` is set.\nfn subject() -> Result<(), ()> {\n    if a {\n        return \
                       Err(());\n    }\n    Ok(())\n}\n";
        assert_eq!(
            all_findings(literal),
            [
                "5:1: `subject` can fail, but its `# Errors` section has no subsection; document \
                 its errors under `## Returned directly` and `## Forwarded from calls`"
            ]
        );
        let misspelled = "/// Loads.\n///\n/// # Errors:\n///\n/// * [`E::A`] if a.\nfn subject() \
                          -> Result<(), E> {\n    Err(E::A)\n}\n";
        assert_eq!(
            all_findings(misspelled),
            ["3:1: write the header as `# Errors`, without the colon"]
        );
        assert_eq!(
            all_findings(&misspelled.replace("/// # Errors:", "/// ## Errors :")),
            ["3:1: write the header as `## Errors`, without the colon"]
        );
    }

    #[test]
    fn forwarded_from_values_content_is_ignored_and_its_presence_is_not_checked() {
        let with_values = |body: &str| {
            subject(&[], &["[`load`]'s errors."], body).replace(
                "fn subject",
                "///\n/// ## Forwarded from values\n///\n/// * Forwards anything [`Error::X`] \
                 if\n/// * The pending result's errors.\nfn subject",
            )
        };
        assert_eq!(
            all_findings(&with_values("    load()?;\n    pending?;\n    Ok(())")),
            Vec::<String>::new()
        );
        assert_eq!(
            all_findings(&with_values("    load()?;\n    Ok(())")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn contexts_in_fns_with_an_imported_anyhow_result_need_no_as_clause() {
        let context_fn = |prefix: &str, direct: &[&str], calls: &[&str]| {
            format!(
                "{prefix}{}",
                subject(direct, calls, "    connect().context(\"c\")?;\n    Ok(())")
                    .replace("Result<(), Error>", "Result<()>")
            )
        };
        let import = "use anyhow::Result;\n";
        assert_eq!(
            checked(&context_fn(import, &[], &["[`connect`]'s errors."])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&context_fn(
                import,
                &["[`anyhow::Error`] if connecting fails."],
                &[]
            )),
            [
                "10:27: `subject` forwards errors from `connect`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`connect`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&context_fn(import, &[], &[])),
            [
                "6:27: `subject` forwards errors from `connect`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`connect`]'s errors.\""
            ]
        );
        let wrapping = "    connect().context(\"c\")?;\n    Ok(())";
        for prefix in ["", "type Result<T> = anyhow::Result<T>;\n"] {
            assert_eq!(
                checked(&context_fn(prefix, &[], &["[`connect`]'s errors."])),
                [format!(
                    "{}:1: `subject` wraps errors from `connect` in an [`anyhow::Error`], but its \
                     bullet has no `as` clause; write \"* [`connect`]'s errors, as \
                     [`anyhow::Error`].\"",
                    7 + prefix.lines().count()
                )],
                "`{prefix}` `{wrapping}`"
            );
            assert_eq!(
                checked(&context_fn(
                    prefix,
                    &[],
                    &["[`connect`]'s errors, as [`anyhow::Error`]."]
                )),
                Vec::<String>::new(),
                "`{prefix}`"
            );
        }
        let own_type = subject(&["[`anyhow::Error`] if anything fails."], &[], "    Ok(())")
            .replace("Result<(), Error>", "anyhow::Result<()>");
        assert_eq!(checked(&own_type), Vec::<String>::new());
        let enum_conversion = format!(
            "enum Error {{ Db(DbError) }}\nimpl From<DbError> for Error {{\n    fn from(error: \
             DbError) -> Self {{ Self::Db(error) }}\n}}\n{}",
            subject(
                &["[`DbError::Corrupted`] if the DB is corrupted."],
                &[],
                "    Err(DbError::Corrupted)?;\n    Ok(())"
            )
            .replace("Result<(), Error>", "anyhow::Result<()>")
        );
        assert_eq!(checked(&enum_conversion), Vec::<String>::new());
    }

    #[test]
    fn trait_declarations_accept_only_returned_directly_or_the_sentence() {
        let declaration = |doc: &str| {
            format!(
                "trait Store {{\n    /// Loads.\n    ///\n{doc}    fn load(&self) -> Result<(), \
                 DbError>;\n}}\n"
            )
        };
        assert_eq!(
            all_findings(&declaration(&errors_doc(
                "    ",
                &[
                    "[`DbError::Sql`] if a DB operation fails.",
                    "[`DbError::JobNotFound`] if no job has the given ID."
                ],
                &[]
            ))),
            Vec::<String>::new()
        );
        assert_eq!(
            all_findings(&declaration(&errors_doc(
                "    ",
                &[
                    "[`DbError::Sql`] or [`DbError::Io`] if it fails.",
                    "[`sqlx::query`]'s errors."
                ],
                &[]
            ))),
            [
                "8:5: a bullet documents one error; write a bullet for each of [`DbError::Sql`] \
                 and [`DbError::Io`]",
                "9:5: a trait method declaration's contract lists errors, not forwarded calls; \
                 replace \"[`sqlx::query`]'s errors\" with the errors it returns",
            ]
        );
        let prose_first = errors_doc("    ", &["[`DbError::Sql`] if a DB operation fails."], &[])
            .replace(
                "    /// # Errors\n",
                "    /// # Errors\n    ///\n    /// Every implementation returns these.\n",
            );
        assert_eq!(
            all_findings(&declaration(&prose_first)),
            [
                "6:5: a trait method declaration's `# Errors` section is either only a `## \
                 Returned directly` subsection or exactly \"Implementations document their \
                 errors.\"; remove the prose before the subsections"
            ]
        );
        let sentence = format!("    /// # Errors\n    ///\n    /// {IMPLEMENTATIONS_SENTENCE}\n");
        assert_eq!(all_findings(&declaration(&sentence)), Vec::<String>::new());
        let both = format!(
            "{sentence}{}",
            errors_doc("    ", &["[`DbError::Sql`] if a DB operation fails."], &[])
                .replace("    /// # Errors\n", "")
        );
        assert_eq!(
            all_findings(&declaration(&both)),
            [
                "6:5: a trait method declaration's `# Errors` section is either only a `## \
                 Returned directly` subsection or exactly \"Implementations document their \
                 errors.\", not both; remove one"
            ]
        );
        assert_eq!(
            all_findings(&declaration(&errors_doc(
                "    ",
                &[],
                &["[`sqlx::query`]'s errors."]
            ))),
            [
                "6:5: a trait method declaration's contract has only a `## Returned directly` \
                 subsection; remove `## Forwarded from calls`"
            ]
        );
        let contract_forms = "a trait method declaration's `# Errors` section is either only a \
                              `## Returned directly` subsection or exactly \"Implementations \
                              document their errors.\"";
        for prose in [
            "Implementations must document their error conditions.",
            "Returns an [`anyhow::Error`] on failure.",
        ] {
            let doc = format!("    /// # Errors\n    ///\n    /// {prose}\n");
            assert_eq!(
                all_findings(&declaration(&doc)),
                [format!("6:5: {contract_forms}")],
                "`{prose}`"
            );
        }
    }

    #[test]
    fn trait_declarations_with_unlinked_or_stray_bullets_get_generic_findings() {
        let declaration = |doc: &str| {
            format!(
                "trait Store {{\n    /// Loads.\n    ///\n{doc}    fn load(&self) -> Result<(), \
                 DbError>;\n}}\n"
            )
        };
        let contract_forms = "a trait method declaration's `# Errors` section is either only a \
                              `## Returned directly` subsection or exactly \"Implementations \
                              document their errors.\"";
        let forwards = errors_doc(
            "    ",
            &["Forwards [`sqlx::query`]'s return values on failure."],
            &[],
        );
        assert_eq!(
            all_findings(&declaration(&forwards)),
            [
                "8:5: start the bullet with a link to the error it documents, such as \"* \
                 [`Error::NotFound`] if ...\""
            ]
        );
        let intro_and_bullets = "    /// # Errors\n    ///\n    /// Returns an error if:\n    \
                                 ///\n    /// * [`DbError::Sql`] if a DB operation fails.\n";
        assert_eq!(
            all_findings(&declaration(intro_and_bullets)),
            [
                format!("6:5: {contract_forms}"),
                "8:5: this bullet is outside the subsections and documents nothing; move it to \
                 `## Returned directly` or `## Forwarded from calls`"
                    .to_owned(),
            ]
        );
        let intro_before_subsection =
            "    /// # Errors\n    ///\n    /// Returns an error if:\n    ///\n    /// ## \
             Returned directly\n    ///\n    /// * [`DbError::Sql`] if a DB operation fails.\n";
        assert_eq!(
            all_findings(&declaration(intro_before_subsection)),
            [format!(
                "6:5: {contract_forms}; remove the prose before the subsections"
            )]
        );
    }

    #[test]
    fn trait_fns_with_a_body_are_checked_like_fns() {
        let default_body =
            "trait Store {\n    /// Loads.\n    ///\n    /// # Errors\n    ///\n    /// \
             Implementations document their errors.\n    fn load(&self) -> Result<(), DbError> \
             {\n        fetch()?;\n        Ok(())\n    }\n}\n";
        assert_eq!(
            all_findings(default_body),
            [
                "6:5: `load` can fail, but its `# Errors` section has no subsection; document its \
                 errors under `## Returned directly` and `## Forwarded from calls`",
                "8:16: `load` forwards errors from `fetch`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`fetch`]'s errors.\"",
            ]
        );
        let opaque_future = "/// Loads.\n///\n/// # Errors\n///\n/// Implementations document \
                             their errors.\n///\n/// ## Forwarded from calls\n///\n/// * Forwards \
                             [`load`]'s return values.\nfn subject() -> impl Future<Output = \
                             Result<(), E>> {\n    ready(Ok(()))\n}\n";
        assert_eq!(
            all_findings(opaque_future),
            ["9:1: this bullet names no function; write \"* [`path::to::func`]'s errors.\""]
        );
    }

    #[test]
    fn same_name_self_calls_in_trait_impls_forward_the_inherent_fn_or_nothing() {
        let trait_impl = |inherent: &str, calls: &[&str], call: &str| {
            let signature = "    fn submit(&self) -> Result<(), Error> {\n";
            format!(
                "{inherent}impl Submitter for Client {{\n{}{signature}        Ok({call}?)\n    \
                 }}\n}}\n",
                errors_doc("    ", &[], calls)
            )
        };
        let inherent = concat!(
            "impl Client {\n",
            "    fn submit(&self) -> Result<(), Error> {\n",
            "        Err(Error::Failed)\n",
            "    }\n",
            "}\n",
        );
        let bullet = "[`Client::submit`]'s errors.";
        for call in [
            "Self::submit(self)",
            "Client::submit(self)",
            "self.submit()",
        ] {
            for calls in [&[bullet][..], &["[`Self::submit`]'s errors."], &[]] {
                assert_eq!(
                    all_findings(&trait_impl("", calls, call)),
                    Vec::<String>::new(),
                    "`{call}` with bullets `{calls:?}`"
                );
            }
            let spelling = if call.starts_with("Client") {
                "Client::submit"
            } else {
                "Self::submit"
            };
            assert_eq!(
                checked(&trait_impl("", &["[`Other::submit`]'s errors."], call)),
                [format!(
                    "6:5: \"[`Other::submit`]'s errors\" names a function whose errors `submit` \
                     never forwards; if it documents a call that `submit` spells differently, \
                     write [`{spelling}`]"
                )],
                "`{call}`"
            );
            assert_eq!(
                checked(&trait_impl(inherent, &[bullet], call)),
                Vec::<String>::new(),
                "`{call}`"
            );
        }
        assert_eq!(
            checked(&trait_impl(inherent, &[], "Self::submit(self)")),
            [
                "9:30: `submit` forwards errors from `Self::submit`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Self::submit`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&trait_impl(inherent, &[], "self.submit()")),
            [
                "9:25: `submit` forwards errors from `Self::submit`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Self::submit`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&trait_impl("", &[bullet], "Submitter::submit(self)")),
            [
                "6:5: \"[`Client::submit`]'s errors\" names a function whose errors `submit` \
                 never forwards"
            ]
        );
    }

    #[test]
    fn same_name_self_calls_in_trait_impls_compose_with_error_adaptors_and_in_place_closures() {
        let trait_impl = |calls: &[&str], call: &str| {
            let signature = "    fn submit(&self) -> Result<(), Error> {\n";
            format!(
                "impl Submitter for Client {{\n{}{signature}        Ok({call}?)\n    }}\n}}\n",
                errors_doc("    ", &[], calls)
            )
        };
        for call in [
            "self.submit().map_err(Into::into)",
            "std::thread::scope(|_| Self::submit(self))",
            "(|| self.submit())()",
        ] {
            for calls in [
                &["[`Client::submit`]'s errors."][..],
                &["[`Self::submit`]'s errors."],
                &[],
            ] {
                assert_eq!(
                    all_findings(&trait_impl(calls, call)),
                    Vec::<String>::new(),
                    "`{call}` with bullets `{calls:?}`"
                );
            }
            assert_eq!(
                checked(&trait_impl(&["[`Other::submit`]'s errors."], call)),
                [
                    "6:5: \"[`Other::submit`]'s errors\" names a function whose errors `submit` \
                     never forwards; if it documents a call that `submit` spells differently, \
                     write [`Self::submit`]"
                ],
                "`{call}`"
            );
        }
        for (call, target, column, described) in [
            (
                "Self::submit(self).context(\"c\")",
                "anyhow::Error",
                43,
                "wraps errors from `Self::submit` in an [`anyhow::Error`]",
            ),
            (
                "std::thread::scope(|_| self.submit().map_err(Error::Wrap))",
                "Error::Wrap",
                70,
                "maps errors from `Self::submit` into [`Error::Wrap`]",
            ),
        ] {
            for callee in ["Client::submit", "Self::submit"] {
                let bullet = format!("[`{callee}`]'s errors, as [`{target}`].");
                assert_eq!(
                    checked(&trait_impl(&[&bullet], call)),
                    Vec::<String>::new(),
                    "`{call}` with bullet `{bullet}`"
                );
            }
            assert_eq!(
                checked(&trait_impl(&[], call)),
                [format!(
                    "4:{column}: `submit` {described}, but `Forwarded from calls` has no bullet \
                     for it; add \"* [`Self::submit`]'s errors, as [`{target}`].\""
                )],
                "`{call}`"
            );
        }
    }

    #[test]
    fn errors_a_helper_builds_are_never_documented_by_forwarding_the_helper() {
        let source_text = |direct: &[&str], calls: &[&str]| {
            format!(
                "fn transport_error(message: &str) -> Error {{\n    \
                 Error::Transport(message.to_owned())\n}}\n{}",
                subject(
                    direct,
                    calls,
                    "    if closed() {\n        return Err(transport_error(\"closed\"));\n    \
                     }\n    Ok(())"
                )
            )
        };
        assert_eq!(
            checked(&source_text(&[], &[])),
            [
                "9:16: `subject` returns [`Error::Transport`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`Error::Transport`] if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(
                &["[`Error::Transport`] if the channel is closed."],
                &[]
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[], &["[`transport_error`]'s errors."])),
            [
                "10:1: \"[`transport_error`]'s errors\" names a function whose errors `subject` \
                 never forwards",
                "13:16: `subject` returns [`Error::Transport`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`Error::Transport`] if ...\""
            ]
        );
    }

    #[test]
    fn unresolved_error_building_helpers_need_a_bullet_for_their_error_type() {
        let in_file = |direct: &[&str]| {
            format!(
                "fn transport_error(message: &str) -> Error {{\n    build(message)\n}}\n{}",
                subject(
                    direct,
                    &[],
                    "    if closed() {\n        return Err(transport_error(\"closed\"));\n    \
                     }\n    Ok(())"
                )
            )
        };
        assert_eq!(
            checked(&in_file(&[])),
            [
                "9:16: `subject` returns the [`Error`] that `transport_error` builds, but \
                 `Returned directly` has no bullet for it; add a bullet for the variant \
                 `transport_error` builds, or \"* [`Error`] if ...\""
            ]
        );
        assert_eq!(
            checked(&in_file(
                &["[`Error::Transport`] if the channel is closed."]
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&in_file(
                &["[`Status::Internal`] if the channel is closed."]
            )),
            [
                "10:1: [`Status::Internal`] is documented under `Returned directly`, but \
                 `subject` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`",
                "13:16: `subject` returns the [`Error`] that `transport_error` builds, but \
                 `Returned directly` has no bullet for it; add a bullet for the variant \
                 `transport_error` builds, or \"* [`Error`] if ...\""
            ]
        );
    }

    #[test]
    fn helpers_of_other_files_need_a_returned_from_bullet_with_the_fns_error_type() {
        let elsewhere = |direct: &[&str]| {
            subject(
                direct,
                &[],
                "    if closed() {\n        return Err(errors::transport(\"closed\"));\n    \
                 }\n    Ok(())",
            )
        };
        assert_eq!(
            checked(&elsewhere(&[])),
            [
                "6:16: `subject` returns the error that `errors::transport` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`Error`] returned from \
                 [`errors::transport`] if ...\""
            ]
        );
        assert_eq!(
            checked(&elsewhere(&["[`Error`] returned from \
                                  [`errors::transport`] if the channel is \
                                  closed."])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&elsewhere(&["[`Error::Transport`] returned from \
                                  [`errors::transport`] if the channel is \
                                  closed."])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&elsewhere(&[
                "[`Status::Internal`] if the channel is closed."
            ])),
            [
                "7:1: [`Status::Internal`] is documented under `Returned directly`, but `subject` \
                 never returns it directly; remove the bullet, or document the call that returns \
                 it under `Forwarded from calls`",
                "10:16: `subject` returns the error that `errors::transport` builds, but \
                 `Returned directly` has no bullet for it; add \"* [`Error`] returned from \
                 [`errors::transport`] if ...\""
            ]
        );
    }

    #[test]
    fn helpers_of_other_files_building_ok_or_errors_need_a_returned_from_bullet() {
        let suggestion = "\"* [`<type>`] returned from [`errors::transport`] if ...\", with the \
                          type that `errors::transport` returns in place of `<type>`";
        for body in [
            "    let v = x.ok_or_else(|| errors::transport(\"closed\"))?;\n    Ok(())",
            "    let v = x.ok_or_else(|| {\n        log();\n        \
             errors::transport(\"closed\")\n    })?;\n    Ok(())",
            "    let v = x.ok_or(errors::transport(\"closed\"))?;\n    Ok(())",
            "    let v = x.ok_or_else(errors::transport)?;\n    Ok(())",
        ] {
            assert_eq!(
                checked(&subject(&[], &[], body)),
                [format!(
                    "5:15: `subject` returns the error that `errors::transport` builds, but \
                     `Returned directly` has no bullet for it; add {suggestion}"
                )],
                "`{body}`"
            );
            assert_eq!(
                checked(&subject(
                    &["[`Error`] if the channel is closed."],
                    &[],
                    body
                )),
                [format!(
                    "7:1: `subject` returns the error that `errors::transport` builds, but its \
                     bullet has no `returned from` clause; write {suggestion}"
                )],
                "`{body}`"
            );
            assert_eq!(
                checked(&subject(
                    &[
                        "[`TransportError`] returned from [`errors::transport`] if the channel is \
                         closed."
                    ],
                    &[],
                    body
                )),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn error_factories_build_their_errors_directly() {
        const TOO_LARGE: &str =
            "[`JobSubmissionError::DecompressedTooLarge`] if the size is too large.";
        let check_size = |direct: &[&str]| {
            format!(
                "/// Checks the size.\n///\n{}fn check_size(size: u64, max: u64) -> Result<u64, \
                 JobSubmissionError> {{\n    let too_large = || \
                 JobSubmissionError::DecompressedTooLarge {{ max_size: max }};\n    if size > max \
                 {{\n        return Err(too_large());\n    }}\n    let doubled = \
                 size.checked_mul(2).ok_or_else(|| too_large())?;\n    Ok(doubled)\n}}\n",
                errors_doc("", direct, &[])
            )
        };
        let double_size = |direct: &[&str]| {
            format!(
                "/// Doubles the size.\n///\n{}fn double_size(size: u64, max: u64) -> Result<u64, \
                 JobSubmissionError> {{\n    let too_large = || \
                 JobSubmissionError::DecompressedTooLarge {{ max_size: max }};\n    let doubled = \
                 size.checked_mul(2).ok_or_else(too_large)?;\n    Ok(doubled)\n}}\n",
                errors_doc("", direct, &[])
            )
        };
        let missing = |fn_name: &str| {
            format!(
                "`{fn_name}` returns [`JobSubmissionError::DecompressedTooLarge`] directly, but \
                 `Returned directly` has no bullet for it; add \"* \
                 [`JobSubmissionError::DecompressedTooLarge`] if ...\""
            )
        };
        assert_eq!(
            checked(&check_size(&[
                "[`JobSubmissionError::Io`] if reading fails."
            ])),
            [
                "7:1: [`JobSubmissionError::Io`] is documented under `Returned directly`, but \
                 `check_size` never returns it directly; remove the bullet, or document the call \
                 that returns it under `Forwarded from calls`"
                    .to_owned(),
                format!("11:16: {}", missing("check_size")),
            ]
        );
        assert_eq!(
            checked(&check_size(&[
                "[`JobSubmissionError`] if the size is too large."
            ])),
            [format!("11:16: {}", missing("check_size"))]
        );
        assert_eq!(checked(&check_size(&[TOO_LARGE])), Vec::<String>::new());
        assert_eq!(
            checked(&double_size(&[])),
            [format!("6:39: {}", missing("double_size"))]
        );
        assert_eq!(
            checked(&double_size(&[
                "[`JobSubmissionError`] if the size is too large."
            ])),
            [format!("10:39: {}", missing("double_size"))]
        );
        assert_eq!(checked(&double_size(&[TOO_LARGE])), Vec::<String>::new());
    }

    #[test]
    fn documented_calls_through_adaptor_closures_and_thread_scopes_are_clean() {
        let source_text = |calls: &str, body: &str| {
            format!(
                "use anyhow::Context;\n\n/// Creates.\n///\n{}fn create(a: &std::path::Path, b: \
                 &std::path::Path, command: &mut std::process::Command) -> anyhow::Result<()> \
                 {{\n{body}\n}}\n",
                errors_doc("", &[], &[calls])
            )
        };
        assert_eq!(
            checked(&source_text(
                "[`std::fs::create_dir_all`]'s errors.",
                "    let create_directory = |directory: &std::path::Path| {\n        \
                 std::fs::create_dir_all(directory)\n            .context(\"failed to create the \
                 directory\")\n    };\n    create_directory(a)?;\n    create_directory(b)"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(
                "[`std::process::Command::spawn`]'s errors.",
                "    std::thread::scope(|_scope| {\n        let child = \
                 command.spawn().context(\"failed to spawn\")?;\n        drop(child);\n        \
                 let result: anyhow::Result<()> = Ok(());\n        result.context(\"failed to \
                 run\")\n    })"
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn in_place_closure_question_marks_need_bullets() {
        assert_eq!(
            checked(&subject(
                &[],
                &["[`store`]'s errors."],
                "    std::thread::scope(|_scope| {\n        load()?;\n        store()\n    })"
            )),
            [
                "10:15: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\""
            ]
        );
    }

    #[test]
    fn closures_called_on_the_spot_convert_at_the_call_site() {
        let conversion = concat!(
            "enum Outer { Inner(Inner) }\n",
            "impl From<Inner> for Outer {\n",
            "    fn from(inner: Inner) -> Self { Self::Inner(inner) }\n",
            "}\n",
        );
        let returned = format!(
            "{conversion}{}",
            subject(
                &["[`Outer::Inner`] if `x` is set."],
                &[],
                "    (|| -> Result<(), Inner> {\n        if x { return Err(Inner::A); }\n        \
                 Ok(())\n    })()?;\n    Ok(())"
            )
            .replace("Result<(), Error>", "Result<(), Outer>")
        );
        assert_eq!(checked(&returned), Vec::<String>::new());
        for target in ["Inner::Wrap", "Outer::Inner"] {
            for body in [
                "    std::thread::scope(|_| -> Result<(), Inner> {\n        match load() \
                 {\n            Ok(()) => Ok(()),\n            Err(error) => \
                 Err(Inner::Wrap(error)),\n        }\n    })?;\n    Ok(())",
                "    (|| -> Result<(), Inner> {\n        if let Err(error) = load() { return \
                 Err(Inner::Wrap(error)); }\n        Ok(())\n    })()?;\n    Ok(())",
            ] {
                let source_text = format!(
                    "{conversion}{}",
                    subject(
                        &[],
                        &[&format!("[`load`]'s errors, as [`{target}`].")],
                        body
                    )
                    .replace("Result<(), Error>", "Result<(), Outer>")
                );
                assert_eq!(checked(&source_text), Vec::<String>::new(), "`{body}`");
            }
        }
    }

    #[test]
    fn let_closures_contribute_only_from_calls_in_a_return_position() {
        let handled_closure = concat!(
            "    let inner = |x: u32| -> anyhow::Result<()> {\n",
            "        load(x)?;\n",
            "        store(x)\n",
            "    };\n",
            "    if inner(1).is_err() {\n",
            "        tracing::warn!(\"first attempt failed\");\n",
            "    }\n",
        );
        let load_bullet = "[`load`]'s errors.";
        let store_bullet = "[`store`]'s errors.";
        let other_bullet = "[`other`]'s errors.";
        assert_eq!(
            checked(&subject(
                &[],
                &[load_bullet, store_bullet],
                &format!("{handled_closure}    inner(2)?;\n    Ok(())")
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[other_bullet],
                &format!("{handled_closure}    inner(2)?;\n    other()")
            )),
            [
                "16:13: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\"",
                "16:13: `subject` forwards errors from `store`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`store`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[other_bullet],
                &format!("{handled_closure}    other()")
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn let_closures_called_by_name_need_their_body_errors_at_the_call() {
        let source_text = |bullets: &str| {
            format!(
                "/// Loads and stores the record.\n///\n/// # Errors\n///\n/// ## Forwarded from \
                 calls\n///\n{bullets}fn run() -> anyhow::Result<()> {{\n    let inner = |x: u32| \
                 -> anyhow::Result<()> {{\n        load(x)?;\n        store(x)\n    }};\n    \
                 inner(1)?;\n    other()\n}}\n\n/// Loads and stores the record through nested \
                 closures.\n///\n/// # Errors\n///\n/// ## Forwarded from calls\n///\n{bullets}fn \
                 run_nested() -> anyhow::Result<()> {{\n    let outer = |x: u32| -> \
                 anyhow::Result<()> {{\n        let inner = |y: u32| -> anyhow::Result<()> {{\n    \
                 load(y)?;\n            store(y)\n        }};\n        inner(x)?;\n        \
                 Ok(())\n    }};\n    outer(1)?;\n    other()\n}}\n"
            )
        };
        assert_eq!(
            checked(&source_text("/// * [`other`]'s errors.\n")),
            [
                "13:13: `run` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\"",
                "13:13: `run` forwards errors from `store`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`store`]'s errors.\"",
                "33:13: `run_nested` forwards errors from `load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`load`]'s errors.\"",
                "33:13: `run_nested` forwards errors from `store`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`store`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text(
                "/// * [`load`]'s errors.\n/// * [`store`]'s errors.\n/// * [`other`]'s errors.\n"
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn let_closure_errors_convert_at_the_call_site() {
        let source_text = |bullet: &str| {
            format!(
                "pub enum Error {{\n    Sql(Inner),\n}}\n\nimpl From<Inner> for Error {{\n    fn \
                 from(e: Inner) -> Self {{\n        Error::Sql(e)\n    }}\n}}\n\n/// Does \
                 things.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// * \
                 {bullet}\nfn subject() -> Result<(), Error> {{\n    let inner = |x: u32| -> \
                 Result<(), Inner> {{\n        if x == 0 {{\n            return \
                 Err(Inner::X);\n        }}\n        Ok(())\n    }};\n    inner(1)?;\n    \
                 Ok(())\n}}\n"
            )
        };
        for bullet in ["[`Error::Sql`] if x.", "[`Inner::X`] if x."] {
            assert_eq!(
                checked(&source_text(bullet)),
                Vec::<String>::new(),
                "`{bullet}`"
            );
        }
        assert_eq!(
            checked(&source_text("[`Inner::Y`] if y.")),
            [
                "17:1: [`Inner::Y`] is documented under `Returned directly`, but `subject` never \
                 returns it directly; remove the bullet, or document the call that returns it \
                 under `Forwarded from calls`",
                "25:13: `subject` returns [`Error::Sql`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Error::Sql`] if ...\"",
            ]
        );
    }

    #[test]
    fn calls_of_let_bound_fn_paths_are_reported() {
        let fetch_pair = |bullet: &str| {
            format!(
                "impl Store {{\n    /// Fetches two records.\n    ///\n    /// # Errors\n    \
                 ///\n    /// ## Forwarded from calls\n    ///\n    /// * {bullet}\n    fn \
                 fetch_pair(&self, a: u64, b: u64) -> Result<(Record, Record), Error> {{\n        \
                 let fetch = Self::load;\n        Ok((fetch(self, a)?, fetch(self, b)?))\n    \
                 }}\n}}\n"
            )
        };
        let reported = |column: u32| {
            format!(
                "11:{column}: `fetch_pair` calls `Self::load` through `fetch`, a `let` binding \
                 that `errors-doc` doesn't follow; call `Self::load` directly"
            )
        };
        assert_eq!(
            checked(&fetch_pair("[`Other::fetch`]'s errors.")),
            [
                "8:5: \"[`Other::fetch`]'s errors\" names a function whose errors `fetch_pair` \
                 never forwards"
                    .to_owned(),
                reported(13),
                reported(30),
            ]
        );
        assert_eq!(
            checked(&fetch_pair("[`Self::load`]'s errors.")),
            [reported(13), reported(30)]
        );
        assert_eq!(
            all_findings(
                "/// Reads the file.\n///\n/// # Errors\n///\n/// The file can't be read.\nfn \
                 subject(p: &Path) -> Result<Vec<u8>, Error> {\n    let read = fs::read;\n    \
                 read(p)\n}\n"
            ),
            [
                "5:1: `subject` can fail, but its `# Errors` section has no subsection; document \
                 its errors under `## Returned directly` and `## Forwarded from calls`",
                "8:5: `subject` calls `fs::read` through `read`, a `let` binding that \
                 `errors-doc` doesn't follow; call `fs::read` directly",
            ]
        );
    }

    #[test]
    fn forwarding_idioms_keep_their_call_bullets() {
        for body in [
            "    match load() {\n        Err(Error::A) => Ok(()),\n        other => other,\n    }",
            "    load().or_else(|e| {\n        if e.is_a() { Ok(()) } else { Err(e) }\n    \
             })?;\n    Ok(())",
            "    let r: Result<(), Error> = load();\n    r?;\n    Ok(())",
            "    let r = load();\n    let s = r;\n    s?;\n    Ok(())",
        ] {
            assert_eq!(
                checked(&subject(&[], &["[`load`]'s errors."], body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn awaited_async_blocks_forward_their_calls() {
        assert_eq!(
            checked(&subject(
                &[],
                &[],
                "    async { load().await?; Ok(()) }.await?;\n    Ok(())"
            )),
            [
                "5:25: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\""
            ]
        );
        for (body, column) in [
            (
                "    let result = async { load().await?; Ok(()) }.await;\n    result",
                38,
            ),
            (
                "    let result = (|| { load()?; Ok(()) })();\n    result.context(\"x\")",
                30,
            ),
        ] {
            assert_eq!(
                checked(&subject(&[], &[], body)),
                [format!(
                    "5:{column}: `subject` forwards errors from `load`, but `Forwarded from \
                     calls` has no bullet for it; add \"* [`load`]'s errors.\""
                )],
                "`{body}`"
            );
            assert_eq!(
                all_findings(&subject(&[], &["[`load`]'s errors."], body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn err_bindings_under_anyhow_contexts_need_an_as_clause_outside_anyhow_fns() {
        for (body, bullet) in [
            (
                "    if let Err(e) = load() {\n        return Err(e.context(\"x\"));\n    }\n    \
                 Ok(())",
                "[`load`]'s errors, as [`anyhow::Error`].",
            ),
            (
                "    match load() {\n        Err(e) => Err(e).with_context(|| \"x\"),\n        \
                 Ok(v) => Ok(v),\n    }",
                "[`load`]'s errors, as [`anyhow::Error`].",
            ),
            (
                "    match load() {\n        Err(e @ Error::A(_)) => return Err(e),\n        _ => \
                 {}\n    }\n    Ok(())",
                "[`load`]'s errors.",
            ),
            (
                "    match load() {\n        Err(e) => Err(e.into()),\n        Ok(v) => \
                 Ok(v),\n    }",
                "[`load`]'s errors, as [`Error`].",
            ),
        ] {
            assert_eq!(
                all_findings(&subject(&[], &[bullet], body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn opaque_sites_and_unresolved_mappers_keep_no_bullets() {
        let stale_direct = |head: &str, has_site: bool| {
            let advice = if has_site {
                "remove the bullet, document the call that returns it under `Forwarded from \
                 calls`, or, if a value that `subject` forwards carries it, move the bullet under \
                 `Forwarded from values`"
            } else {
                "remove the bullet, or document the call that returns it under `Forwarded from \
                 calls`"
            };
            format!(
                "7:1: [`{head}`] is documented under `Returned directly`, but `subject` never \
                 returns it directly; {advice}"
            )
        };
        let stale_call = |line: usize, callee: &str| {
            format!(
                "{line}:1: \"[`{callee}`]'s errors\" names a function whose errors `subject` \
                 never forwards from a call; remove the bullet, or, if a value that `subject` \
                 forwards carries them, move the bullet under `Forwarded from values`"
            )
        };
        assert_eq!(
            checked(&subject(
                &["[`tokio::task::JoinError`] if the task panics."],
                &[],
                "    handle.await?;\n    Ok(())"
            )),
            [stale_direct("tokio::task::JoinError", true)]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &["[`send`]'s errors, as [`Status`]."],
                "    send().map_err(to_status)?;\n    Ok(())"
            )),
            [stale_direct("Error::A", false)]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`foo`]'s errors."],
                "    let r = Wrapper { inner: foo() };\n    r.inner?;\n    Ok(())"
            )),
            [stale_call(7, "foo")]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`upload`]'s errors."],
                "    let handle = Listener::spawn(a, upload());
    handle.await??;
    Ok(())"
            )),
            [stale_call(7, "upload")]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &["[`load`]'s errors, as [`Error::Archive`]."],
                "    match load() {\n        Err(e) => Err(e.in_archive(1)),\n        Ok(v) => \
                 Ok(v),\n    }"
            )),
            [stale_direct("Error::A", false)]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`mentioned`]'s errors."],
                "    let f = mentioned;\n    cursor.map(|r| {\n        r?;\n        Ok(())\n    \
                 });\n    Ok(())"
            )),
            [
                "7:1: \"[`mentioned`]'s errors\" names a function whose errors `subject` never \
                 forwards"
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &[],
                "    Err(self.err.clone())"
            )),
            [stale_direct("Error::A", true)]
        );
        let cloned_field_into = format!(
            "{}fn other() {{\n    helper();\n}}\n",
            subject(
                &[],
                &["[`helper`]'s errors."],
                "    Err(self.err.clone().into())"
            )
        );
        assert_eq!(checked(&cloned_field_into), [stale_call(7, "helper")]);
    }

    #[test]
    fn stale_bullets_beside_sites_of_awaited_async_blocks_may_move_to_forwarded_from_values() {
        let tail_awaited = format!(
            "{}fn other() {{\n    helper();\n}}\n",
            subject(
                &[],
                &["[`helper`]'s errors."],
                "    async {\n        pending?;\n        Ok(())\n    }\n    .await"
            )
        );
        assert_eq!(
            checked(&tail_awaited),
            [
                "7:1: \"[`helper`]'s errors\" names a function whose errors `subject` never \
                 forwards from a call; remove the bullet, or, if a value that `subject` forwards \
                 carries them, move the bullet under `Forwarded from values`"
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &[],
                "    async {\n        pending.map_err(to_error)?;\n        Ok(())\n    }\n    \
                 .await"
            )),
            [
                "7:1: [`Error::A`] is documented under `Returned directly`, but `subject` never \
                 returns it directly; remove the bullet, document the call that returns it under \
                 `Forwarded from calls`, or, if a value that `subject` forwards carries it, move \
                 the bullet under `Forwarded from values`"
            ]
        );
    }

    #[test]
    fn forwarding_idioms_and_literal_errors_affect_reverse_checks() {
        assert_eq!(
            checked(&subject(
                &[],
                &["[`helper`]'s errors."],
                "    let t = quote::quote! { let v = #f(input)?; };\n    helper;\n    Ok(())"
            )),
            [
                "7:1: \"[`helper`]'s errors\" names a function whose errors `subject` never \
                 forwards"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[],
                "    let r: Result<u8, Error> = read();\n    r?;\n    Ok(())"
            )),
            [
                "6:6: `subject` forwards errors from `read`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`read`]'s errors.\""
            ]
        );
        let stale = [
            "7:1: [`Error::A`] is documented under `Returned directly`, but `subject` never \
             returns it directly; remove the bullet, or document the call that returns it under \
             `Forwarded from calls`",
        ];
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &[],
                "    x.ok_or_else(|| 0)?;\n    Ok(())"
            )),
            stale
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::A`] if a."],
                &[],
                "    Err(\"boom\".to_owned())"
            )),
            stale
        );
    }

    #[test]
    fn for_loop_bindings_hide_an_outer_call_binding() {
        assert_eq!(
            checked(&subject(
                &[],
                &[],
                "    let r = open();\n    drop(r);\n    for r in rx {\n        r?;\n    }\n    \
                 Ok(())"
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn err_bindings_passed_on_in_nested_branches_forward_the_matched_call() {
        for (arm, position) in [
            (
                "Err(e) => {\n            if eof {\n                return Err(e);\n            \
                 }\n            Ok(())\n        }",
                "5:11",
            ),
            ("Err(e) => if eof { Err(e) } else { Ok(()) },", "5:11"),
            (
                "Err(e) => match e.hint {\n            Some(_) => Ok(()),\n            None => \
                 Err(e),\n        },",
                "5:11",
            ),
            (
                "Err(e) => {\n            if eof {\n                Err(e)?;\n            \
                 }\n            Ok(())\n        }",
                "9:23",
            ),
        ] {
            let body =
                format!("    match parse() {{\n        Ok(p) => Ok(p),\n        {arm}\n    }}");
            assert_eq!(
                checked(&subject(&[], &[], &body)),
                [format!(
                    "{position}: `subject` forwards errors from `parse`, but `Forwarded from \
                     calls` has no bullet for it; add \"* [`parse`]'s errors.\""
                )],
                "`{arm}`"
            );
            assert_eq!(
                checked(&subject(&[], &["[`parse`]'s errors."], &body)),
                Vec::<String>::new(),
                "`{arm}`"
            );
        }
    }

    #[test]
    fn traced_join_errors_need_their_fixed_head() {
        let index = "    let handle = tokio::spawn(run_indexer(cfg));\n    let stats = \
                     handle.await.map_err(Error::TaskJoin)??;\n    Ok(stats)";
        let join_error = "[`tokio::task::JoinError`], as [`Error::TaskJoin`], if the indexing \
                          task panics or is cancelled.";
        let run_indexer = "[`run_indexer`]'s errors.";
        assert_eq!(
            checked(&subject(&[join_error], &[run_indexer], index)),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(&[], &[run_indexer], index)),
            [
                "10:54: `subject` returns [`tokio::task::JoinError`] directly, mapped into \
                 [`Error::TaskJoin`], but `Returned directly` has no bullet for it; add \"* \
                 [`tokio::task::JoinError`], as [`Error::TaskJoin`], if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`tokio::task::JoinError`] if the indexing task panics."],
                &[run_indexer],
                index
            )),
            [
                "7:1: `subject` returns [`tokio::task::JoinError`] directly, mapped into \
                 [`Error::TaskJoin`], but its bullet has no `as` clause; write \"* \
                 [`tokio::task::JoinError`], as [`Error::TaskJoin`], if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::TaskJoin`] if the indexing task panics."],
                &[run_indexer],
                index
            )),
            [
                "7:1: [`Error::TaskJoin`] is what `subject` maps [`tokio::task::JoinError`] into; \
                 replace the bullet with \"* [`tokio::task::JoinError`], as [`Error::TaskJoin`], \
                 if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &[join_error],
                &[run_indexer, "[`tokio::spawn`]'s errors."],
                index
            )),
            [
                "12:1: \"[`tokio::spawn`]'s errors\" names a function whose errors `subject` \
                 never forwards"
            ]
        );
    }

    #[test]
    fn joined_threads_and_imported_heads_need_the_fixed_head() {
        let thread = "    let h = std::thread::spawn(move || work());\n    h.join().map_err(|_| \
                      Error::Panic)?";
        assert_eq!(
            checked(&subject(
                &["[`std::thread::Result`], as [`Error::Panic`], if the thread panics."],
                &["[`work`]'s errors."],
                thread
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(&[], &["[`work`]'s errors."], thread)),
            [
                "10:39: `subject` returns [`std::thread::Result`] directly, mapped into \
                 [`Error::Panic`], but `Returned directly` has no bullet for it; add \"* \
                 [`std::thread::Result`], as [`Error::Panic`], if ...\""
            ]
        );

        let imported = format!(
            "use tokio::task::JoinError;\nuse std::thread;\n{}",
            subject(
                &[
                    "[`JoinError`] if the task panics.",
                    "[`thread::Result`] if the thread panics.",
                ],
                &["[`run`]'s errors."],
                "    tokio::spawn(run()).await??;\n    std::thread::spawn(|| run()).join()?"
            )
        );
        assert_eq!(checked(&imported), Vec::<String>::new());

        let anyhow_thread = |head: &str| {
            format!(
                "/// Joins.\n///\n{}fn subject() -> anyhow::Result<()> {{\n    let h = \
                 std::thread::spawn(|| Ok(()));\n    h.join().map_err(|_| \
                 anyhow::anyhow!(\"panicked\"))?\n}}\n",
                errors_doc("", &[head], &[])
            )
        };
        assert_eq!(
            checked(&anyhow_thread(
                "[`std::thread::Result`] if the thread panics."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&anyhow_thread(
                "[`std::thread::Result`], as [`anyhow::Error`], if the thread panics."
            )),
            [
                "7:1: `subject` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`std::thread::Result`], as [`anyhow::Error`]\" has one; write \"* \
                 [`std::thread::Result`] if ...\""
            ]
        );
        assert_eq!(
            checked(&anyhow_thread("[`anyhow::Error`] if the thread panics.")),
            [
                "7:1: [`anyhow::Error`] is what `subject` maps [`std::thread::Result`] into; \
                 replace the bullet with \"* [`std::thread::Result`] if ...\""
            ]
        );
    }

    #[test]
    fn errors_of_closures_passed_to_mapped_calls_need_the_calls_mapping() {
        let context = "    retry(|| Err(Error::Closed)).context(\"c\")?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &["[`Error::Closed`] if closed."],
                &["[`retry`]'s errors, as [`anyhow::Error`]."],
                context
            )),
            [
                "7:1: `subject` returns [`Error::Closed`] directly, mapped into \
                 [`anyhow::Error`], but its bullet has no `as` clause; write \"* \
                 [`Error::Closed`], as [`anyhow::Error`], if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::Closed`], as [`anyhow::Error`], if closed."],
                &["[`retry`]'s errors, as [`anyhow::Error`]."],
                context
            )),
            Vec::<String>::new()
        );
        let wrapped = "    retry(|| Err(Outer::V(Inner::X))).map_err(Error::A)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &["[`Outer::V`], as [`Error::A`], if x."],
                &["[`retry`]'s errors, as [`Error::A`]."],
                wrapped
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &["[`Inner::X`], as [`Error::A`], if x."],
                &["[`retry`]'s errors, as [`Error::A`]."],
                wrapped
            )),
            [
                "7:1: [`Inner::X`] names data of [`Outer::V`], which is the head of the error \
                 that `subject` builds; remove the bullet",
                "13:14: `subject` returns [`Outer::V`] directly, mapped into [`Error::A`], but \
                 `Returned directly` has no bullet for it; add \"* [`Outer::V`], as [`Error::A`], \
                 if ...\""
            ]
        );
    }

    #[test]
    fn helpers_that_fail_the_pass_through_rules_are_mappers() {
        let source_text = |calls: &[&str]| {
            format!(
                "async fn classify_async(error: Error) -> Error {{\n    if invalid(&error) {{\n    \
                     return Error::Invalid;\n    }}\n    error\n}}\n{}",
                subject(
                    &[],
                    calls,
                    "    match insert() {\n        Ok(()) => Ok(()),\n        Err(e) => \
                     Err(classify_async(e).await),\n    }"
                )
            )
        };
        assert_eq!(
            checked(&source_text(&["[`insert`]'s errors."])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[
                "[`insert`]'s errors, as [`Error::Invalid`]."
            ])),
            [
                "13:1: `subject` forwards errors from `insert` in more than one way (mapped into \
                 [`Error::Invalid`] and mapped another way), which takes no `as` clause, but its \
                 bullet says \", as [`Error::Invalid`]\"; write \"* [`insert`]'s errors.\""
            ]
        );
    }
    #[test]
    fn helpers_changing_their_error_parameter_are_mappers() {
        let source_text = |body: &str, calls: &[&str]| {
            format!(
                "fn classify(error: Error) -> Error {{\n    if invalid(&error) {{\n        return \
                 Error::Invalid;\n    }}\n    error\n}}\nfn reassign(mut error: Error) -> Error \
                 {{\n    if invalid(&error) {{\n        error = Error::Invalid;\n    }}\n    \
                 error\n}}\n{}",
                subject(&[], calls, body)
            )
        };
        let reassigned = "    insert().map_err(reassign)";
        assert_eq!(
            checked(&source_text(reassigned, &["[`insert`]'s errors."])),
            [
                "19:1: `subject` maps errors from `insert` with `reassign`, which `errors-doc` \
                 can't resolve, but its bullet has no `as` clause; write \"* [`insert`]'s errors, \
                 as [..].\", naming what the errors become in place of `[..]`"
            ]
        );
        assert_eq!(
            checked(&source_text(
                reassigned,
                &["[`insert`]'s errors, as [`Error::Invalid`]."]
            )),
            Vec::<String>::new()
        );

        let shadowed = "    insert().map_err(|e| {\n        let e = Error::Other;\n        \
                        classify(e)\n    })";
        let mutated = "    insert().map_err(|mut e| {\n        e = Error::Other;\n        \
                       classify(e)\n    })";
        for body in [shadowed, mutated] {
            assert_eq!(
                checked(&source_text(body, &["[`insert`]'s errors."])),
                Vec::<String>::new(),
                "{body}"
            );
        }
    }

    #[test]
    fn wrapped_awaited_futures_need_the_wrapped_calls_bullet() {
        let prepare = |body: &str, bullet: &str| {
            format!(
                "/// Prepares the children.\n///\n/// # Returns\n///\n/// The prepared children \
                 on success.\n///\n/// # Errors\n///\n/// ## Forwarded from calls\n///\n/// * \
                 {bullet}\npub async fn prepare(submission: Submission) -> \
                 Result<Vec<PreparedChild>, Error> {{\n    let mut children = \
                 Vec::new();\n{body}\n}}\n"
            )
        };
        for (body, position) in [
            (
                "    let f = Box::pin(PreparedChild::create(submission));\n    \
                 children.push(f.await?);\n    Ok(children)",
                "15:26",
            ),
            (
                "    children.push(Box::pin(PreparedChild::create(submission)).await?);\n    \
                 Ok(children)",
                "14:68",
            ),
            (
                "    Box::pin(PreparedChild::create(submission)).await.map(|child| vec![child])",
                "14:29",
            ),
            (
                "    let f = PreparedChild::create(submission).boxed();\n    \
                 children.push(f.await?);\n    Ok(children)",
                "15:26",
            ),
            (
                "    let f = std::pin::pin!(PreparedChild::create(submission));\n    \
                 children.push(f.await?);\n    Ok(children)",
                "15:26",
            ),
            (
                "    let f = PreparedChild::create(submission);\n    tokio::pin!(f);\n    \
                 children.push(f.await?);\n    Ok(children)",
                "16:26",
            ),
        ] {
            assert_eq!(
                checked(&prepare(body, "[`PreparedChild::create`]'s errors.")),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                checked(&prepare(body, "[`Box::pin`]'s errors.")),
                [
                    "11:1: \"[`Box::pin`]'s errors\" names a function whose errors `prepare` \
                     never forwards"
                        .to_owned(),
                    format!(
                        "{position}: `prepare` forwards errors from `PreparedChild::create`, but \
                         `Forwarded from calls` has no bullet for it; add \"* \
                         [`PreparedChild::create`]'s errors.\""
                    ),
                ],
                "`{body}`"
            );
        }
    }

    #[test]
    fn adaptors_on_wrapped_futures_need_the_wrapped_calls_as_clause() {
        let body = "    Box::pin(load()).await.map_err(Error::Io)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &["[`load`]'s errors."], body)),
            [
                "7:1: `subject` maps errors from `load` into [`Error::Io`], but its bullet has no \
                 `as` clause; write \"* [`load`]'s errors, as [`Error::Io`].\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`]'s errors, as [`Error::Io`]."],
                body
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn arguments_passed_by_name_are_no_spellings_of_the_call() {
        let source_text = concat!(
            "/// Runs both.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `a`'s errors.\n",
            "pub async fn run(\n",
            "    a: impl AsyncFnOnce() -> anyhow::Result<()>,\n",
            "    b: impl FnOnce() -> HookContext,\n",
            ") -> anyhow::Result<()> {\n",
            "    helper(a, b).await?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"`a`'s errors\" names a function whose errors `run` never forwards",
                "12:23: `run` forwards errors from `helper`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`helper`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace("* `a`'s errors.", "* [`helper`]'s errors.")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn fn_paths_and_callable_parameters_passed_by_name_need_the_callees_bullet() {
        let source_text = concat!(
            "fn is_ok(status: &Status) -> bool {\n",
            "    status.ok()\n",
            "}\n",
            "\n",
            "/// Calls.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`is_ok`]'s errors.\n",
            "pub async fn call<GrpcCall: FnMut() -> Fut>(grpc_call: GrpcCall) -> Result<u8, \
             Status> {\n",
            "    retry(3, grpc_call, is_ok).await\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:1: \"[`is_ok`]'s errors\" names a function whose errors `call` never forwards",
                "13:5: `call` forwards errors from `retry`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`retry`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace("* [`is_ok`]'s errors.", "* [`retry`]'s errors.")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn qualified_fn_paths_passed_to_a_method_need_the_methods_bullet() {
        let source_text = concat!(
            "struct Cache {\n",
            "    cell: OnceCell<u8>,\n",
            "}\n",
            "\n",
            "impl Cache {\n",
            "    /// Gets the value.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`OnceCell::get_or_try_init`]'s errors.\n",
            "    pub async fn get(&self) -> Result<&u8, Error> {\n",
            "        let value = self.cell.get_or_try_init(Self::init).await?;\n",
            "        Ok(value)\n",
            "    }\n",
            "\n",
            "    /// Gets the value.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Self::init`]'s errors.\n",
            "    pub async fn get_stale(&self) -> Result<&u8, Error> {\n",
            "        self.cell.get_or_try_init(Self::init).await\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "24:5: \"[`Self::init`]'s errors\" names a function whose errors `get_stale` \
                 never forwards",
                "26:19: `get_stale` forwards errors from `get_or_try_init`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`<type>::get_or_try_init`]'s errors.\", \
                 with the method's type or trait in place of `<type>`",
            ]
        );
    }

    #[test]
    fn closures_passed_to_a_call_are_unwrapped_beside_its_bullet() {
        let source_text = concat!(
            "fn is_ok(status: &Status) -> bool {\n",
            "    status.ok()\n",
            "}\n",
            "\n",
            "/// Calls.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors.\n",
            "/// * `grpc_call`'s errors.\n",
            "pub async fn call<GrpcCall: FnMut(&Req) -> Fut>(\n",
            "    grpc_call: GrpcCall,\n",
            "    req: Req,\n",
            ") -> Result<u8, Status> {\n",
            "    retry(3, || async { grpc_call(&req).await }, is_ok).await\n",
            "}\n",
            "\n",
            "/// Calls.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors.\n",
            "pub async fn call_undocumented<GrpcCall: FnMut(&Req) -> Fut>(\n",
            "    grpc_call: GrpcCall,\n",
            "    req: Req,\n",
            ") -> Result<u8, Status> {\n",
            "    retry(3, || async { grpc_call(&req).await }, is_ok).await\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "31:25: `call_undocumented` forwards errors from `grpc_call`, but `Forwarded from \
                 calls` has no bullet for it; add \"* `grpc_call`'s errors.\"",
            ]
        );
    }

    #[test]
    fn spawned_tasks_forward_what_they_run_by_name() {
        let source_text = concat!(
            "fn compute() -> Result<u8, Error> {\n",
            "    Err(Error::A)\n",
            "}\n",
            "\n",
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
            "pub async fn spawn_fn() -> Result<u8, Error> {\n",
            "    let value = tokio::task::spawn_blocking(compute).await??;\n",
            "    Ok(value)\n",
            "}\n",
            "\n",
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
            "/// * `job`'s errors.\n",
            "pub async fn spawn_param(\n",
            "    job: impl FnOnce() -> Result<u8, Error> + Send + 'static,\n",
            ") -> Result<u8, Error> {\n",
            "    let value = tokio::task::spawn_blocking(job).await??;\n",
            "    Ok(value)\n",
            "}\n",
            "\n",
            "/// Hands the body to a task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "/// * `body`'s errors.\n",
            "pub fn hand_over(\n",
            "    tracker: &Tracker,\n",
            "    body: impl Future<Output = Result<(), Error>>,\n",
            ") -> Result<(), Error> {\n",
            "    check()?;\n",
            "    let handle = tracker.spawn(body);\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn adaptors_sinks_and_future_wrappers_forward_what_they_are_given() {
        let source_text = concat!(
            "fn parse(x: u8) -> Result<u8, Error> {\n",
            "    Err(Error::A)\n",
            "}\n",
            "\n",
            "/// Parses.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "/// * [`parse`]'s errors.\n",
            "pub fn chained(items: Vec<u8>) -> Result<Vec<u8>, Error> {\n",
            "    load().and_then(parse)?;\n",
            "    items.into_iter().map(parse).collect()\n",
            "}\n",
            "\n",
            "/// Awaits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `fut`'s errors.\n",
            "pub async fn wrapped(fut: impl Future<Output = Result<u8, Error>>) -> Result<u8, \
             Error> {\n",
            "    Box::pin(fut).await\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn let_closures_sink_callables_and_called_parameters_keep_their_bullets() {
        let source_text = concat!(
            "/// Retries.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors.\n",
            "/// * [`load`]'s errors.\n",
            "fn named_closure() -> Result<(), Error> {\n",
            "    let attempt = || load();\n",
            "    retry(attempt)?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Parses.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`parse`]'s errors.\n",
            "fn sink(lines: &[String]) -> Result<Vec<u8>, Error> {\n",
            "    lines.iter().map(parse).collect::<Result<Vec<u8>, Error>>()\n",
            "}\n",
            "\n",
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `fut`'s errors.\n",
            "async fn awaited(fut: impl Future<Output = Result<(), Error>>) -> Result<(), Error> \
             {\n",
            "    fut.await?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Decodes.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `decode`'s errors.\n",
            "fn called(decode: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {\n",
            "    decode()?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn callable_parameter_bullets_are_not_kept_by_a_mention() {
        let source_text = concat!(
            "struct Registry {\n",
            "    hooks: Vec<Hook>,\n",
            "}\n",
            "\n",
            "impl Registry {\n",
            "    /// Registers a hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Self::check`]'s errors.\n",
            "    /// * `hook`'s errors.\n",
            "    pub fn register(&mut self, hook: impl Fn() -> Result<(), Error>) -> Result<(), \
             Error> {\n",
            "        self.check()?;\n",
            "        self.hooks.push(hook);\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            ["13:5: \"`hook`'s errors\" names a function whose errors `register` never forwards",]
        );
    }

    #[test]
    fn callable_parameter_bullets_are_kept_only_for_a_spawned_task() {
        let source_text = concat!(
            "/// Spawns.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `body`'s errors.\n",
            "/// * [`register`]'s errors.\n",
            "fn spawns(tracker: &Tracker, body: impl Future<Output = Result<(), Error>>) -> \
             Result<(), Error> {\n",
            "    let handle = tracker.spawn(body);\n",
            "    register(handle)?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Stores.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `body`'s errors.\n",
            "/// * [`register`]'s errors.\n",
            "fn stores(queue: &Queue, body: impl Future<Output = Result<(), Error>>) -> \
             Result<(), Error> {\n",
            "    register(queue.wrap(body))?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            ["21:1: \"`body`'s errors\" names a function whose errors `stores` never forwards",]
        );
    }

    #[test]
    fn named_futures_passed_to_timeout_need_its_bullet() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `fut`'s errors.\n",
            "pub async fn timed(fut: impl Future<Output = u8>) -> Result<u8, Elapsed> {\n",
            "    tokio::time::timeout(LIMIT, fut).await\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"`fut`'s errors\" names a function whose errors `timed` never forwards",
                "9:18: `timed` forwards errors from `tokio::time::timeout`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`tokio::time::timeout`]'s errors.\"",
            ]
        );
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "async fn timed(d: Duration, fut: impl Future<Output = Result<(), Error>>) -> \
             Result<(), Error> {\n",
            "    timeout(d, fut).await??;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            all_findings(source_text),
            [
                "3:1: `timed` can fail, but its `# Errors` section has no subsection; document \
                 its errors under `## Returned directly` and `## Forwarded from calls`",
                "5:26: `timed` forwards errors from `timeout`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`timeout`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn for_bindings_are_not_same_named_fns_of_test_modules() {
        let source_text = concat!(
            "/// Plans the events.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`event`]'s errors.\n",
            "fn plan_events(planner: &mut Planner, events: &[Event]) -> Result<(), Error> {\n",
            "    for event in events {\n",
            "        planner.plan_event(event)?;\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    fn event(id: u64) -> Event {\n",
            "        Event { id }\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`event`]'s errors\" names a function whose errors `plan_events` never \
                 forwards",
                "10:34: `plan_events` forwards errors from `plan_event`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`<type>::plan_event`]'s errors.\", with \
                 the method's type or trait in place of `<type>`",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "* [`event`]'s errors.",
                "* [`Planner::plan_event`]'s errors."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn local_bindings_shadow_same_file_mapper_fns_until_their_block_ends() {
        let source_text = concat!(
            "fn wrap(error: io::Error) -> Error {\n",
            "    Error::Wrapped(error)\n",
            "}\n",
            "\n",
            "/// Loads with a mapper bound by `let`.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::Other`].\n",
            "fn let_binding(source: &Source) -> Result<(), Error> {\n",
            "    let wrap = source.mapper();\n",
            "    load().map_err(wrap)?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Loads with the file's mapper.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::Other`].\n",
            "fn no_binding(source: &Source) -> Result<(), Error> {\n",
            "    {\n",
            "        let wrap = source.mapper();\n",
            "        source.check(wrap);\n",
            "    }\n",
            "    load().map_err(wrap)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "24:1: `no_binding` maps errors from `load` into [`Error::Wrapped`], but its \
                 bullet says \", as [`Error::Other`]\"; write \"* [`load`]'s errors, as \
                 [`Error::Wrapped`].\"",
            ]
        );
    }

    #[test]
    fn spawned_fns_of_nested_test_modules_are_untraced() {
        let source_text = concat!(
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
            "\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    fn compute() -> Result<u8, Error> {\n",
            "        Ok(1)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:1: \"[`compute`]'s errors\" names a function whose errors `run` never \
                 forwards from a call; remove the bullet, or, if a value that `run` forwards \
                 carries them, move the bullet under `Forwarded from values`",
            ]
        );
    }

    #[test]
    fn variant_mappers_are_targeted_by_the_variant() {
        let source_text = concat!(
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`u32::try_from`]'s errors, as [`WireError::Overflow`].\n",
            "pub fn accepted(n: usize) -> Result<u32, WireError> {\n",
            "    u32::try_from(n).map_err(|_| WireError::Overflow(String::new()))\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`u32::try_from`]'s errors, as [`String`].\n",
            "pub fn nested_ctor(n: usize) -> Result<u32, WireError> {\n",
            "    u32::try_from(n).map_err(|_| WireError::Overflow(String::new()))\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`u32::try_from`]'s errors.\n",
            "pub fn nested_default(n: usize) -> Result<u32, WireError> {\n",
            "    u32::try_from(n).map_err(|_| WireError::Overflow(Default::default()))\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`u32::try_from`]'s errors, as [`Detail`].\n",
            "pub fn nested_new(n: usize) -> Result<u32, WireError> {\n",
            "    u32::try_from(n).map_err(|e| WireError::Detailed(Detail::new(e)))\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`u32::try_from`]'s errors, as [`Inner::Bad`].\n",
            "pub fn nested_variant(n: usize) -> Result<u32, WireError> {\n",
            "    u32::try_from(n).map_err(|_| WireError::Wrapped(Inner::Bad))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "18:1: `nested_ctor` maps errors from `u32::try_from` into \
                 [`WireError::Overflow`], but its bullet says \", as [`String`]\"; write \"* \
                 [`u32::try_from`]'s errors, as [`WireError::Overflow`].\"",
                "29:1: `nested_default` maps errors from `u32::try_from` into \
                 [`WireError::Overflow`], but its bullet has no `as` clause; write \"* \
                 [`u32::try_from`]'s errors, as [`WireError::Overflow`].\"",
                "40:1: `nested_new` maps errors from `u32::try_from` into \
                 [`WireError::Detailed`], but its bullet says \", as [`Detail`]\"; write \"* \
                 [`u32::try_from`]'s errors, as [`WireError::Detailed`].\"",
                "51:1: `nested_variant` maps errors from `u32::try_from` into \
                 [`WireError::Wrapped`], but its bullet says \", as [`Inner::Bad`]\"; write \"* \
                 [`u32::try_from`]'s errors, as [`WireError::Wrapped`].\"",
            ]
        );
    }

    #[test]
    fn mapped_join_failures_and_err_arms_are_targeted_by_the_variant() {
        let source_text = concat!(
            "/// Computes.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`], as [`String`], if the task panics.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`compute`]'s errors.\n",
            "/// * [`load`]'s errors, as [`Detail`].\n",
            "pub async fn run() -> Result<u8, Error> {\n",
            "    let value = tokio::task::spawn_blocking(|| compute())\n",
            "        .await\n",
            "        .map_err(|_| Error::Join(String::new()))??;\n",
            "    match load() {\n",
            "        Ok(_) => Ok(value),\n",
            "        Err(e) => Err(Error::Load(Detail::new(e))),\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` returns [`tokio::task::JoinError`] directly, mapped into \
                 [`Error::Join`], but its bullet says \", as [`String`]\"; write \"* \
                 [`tokio::task::JoinError`], as [`Error::Join`], if ...\"",
                "12:1: `run` maps errors from `load` into [`Error::Load`], but its bullet says \
                 \", as [`Detail`]\"; write \"* [`load`]'s errors, as [`Error::Load`].\"",
            ]
        );
        let source_text = source_text
            .replace("as [`String`], if", "as [`Error::Join`], if")
            .replace("as [`Detail`]", "as [`Error::Load`]");
        assert_eq!(checked(&source_text), Vec::<String>::new());
        let source_text = concat!(
            "/// Computes.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Join`] if the task panics.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`compute`]'s errors.\n",
            "pub async fn run() -> Result<u8, Error> {\n",
            "    let value = tokio::task::spawn_blocking(|| compute())\n",
            "        .await\n",
            "        .map_err(|_| Error::Join(String::new()))??;\n",
            "    Ok(value)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Error::Join`] is what `run` maps [`tokio::task::JoinError`] into; replace \
                 the bullet with \"* [`tokio::task::JoinError`], as [`Error::Join`], if ...\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace("[`Error::Join`] if", "[`String`] if")),
            [
                "7:1: [`String`] names data of [`Error::Join`], which is the head of the error \
                 that `run` builds; remove the bullet",
                "15:49: `run` returns [`tokio::task::JoinError`] directly, mapped into \
                 [`Error::Join`], but `Returned directly` has no bullet for it; add \"* \
                 [`tokio::task::JoinError`], as [`Error::Join`], if ...\"",
            ]
        );
    }

    #[test]
    fn variant_targets_are_named_once() {
        let source_text = concat!(
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn both(n: usize) -> Result<u32, Outer> {\n",
            "    load(n).map_err(|e| if e.is_a() { Outer::V(Inner::A) } else { Outer::V(Inner::B) \
             })\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Outer::V`].\n",
            "pub fn both_ok(n: usize) -> Result<u32, Outer> {\n",
            "    load(n).map_err(|e| if e.is_a() { Outer::V(Inner::A) } else { Outer::V(Inner::B) \
             })\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn two(n: usize) -> Result<u32, Outer> {\n",
            "    load(n).map_err(|e| if e.is_a() { Outer::V(Inner::A) } else { Outer::W(Inner::B) \
             })\n",
            "}\n",
            "\n",
            "/// Converts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::A`] if bad.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Outer::V`].\n",
            "pub fn head(n: usize) -> Result<u32, Outer> {\n",
            "    load(n).map_err(|_| Outer::V(Inner::A))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `both` maps errors from `load` into [`Outer::V`], but its bullet has no \
                 `as` clause; write \"* [`load`]'s errors, as [`Outer::V`].\"",
                "40:1: [`Inner::A`] names data of [`Outer::V`], which is the head of the error \
                 that `head` builds; remove the bullet",
            ]
        );
        assert_eq!(
            checked(&source_text.replace("[`Inner::A`] if bad.", "[`Outer::V`] if bad.")),
            [
                "7:1: `both` maps errors from `load` into [`Outer::V`], but its bullet has no \
                 `as` clause; write \"* [`load`]'s errors, as [`Outer::V`].\"",
                "40:1: [`Outer::V`] is what `head` maps `load`'s errors into, which \"* \
                 [`load`]'s errors, as [`Outer::V`].\" documents under `Forwarded from calls`; \
                 remove the bullet",
            ]
        );
    }

    #[test]
    fn errors_returned_directly_are_named_by_the_outermost_variant_around_a_constructor() {
        let source_text = concat!(
            "/// Checks.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::Leaf`], as [`Outer::Wrap`], if `n` is too small.\n",
            "pub fn check(n: usize) -> Result<u32, WireError> {\n",
            "    if n < 1 {\n",
            "        return Err(Outer::Wrap(Inner::Leaf));\n",
            "    }\n",
            "    if n > 3 {\n",
            "        return Err(WireError::Overflow(String::new()));\n",
            "    }\n",
            "    Ok(1)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `check` returns [`Outer::Wrap`] directly without converting it, but its \
                 bullet names [`Inner::Leaf`] and says \", as [`Outer::Wrap`]\"; name the error \
                 by its outermost constructor, as \"* [`Outer::Wrap`] if ...\"",
                "13:16: `check` returns [`WireError::Overflow`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`WireError::Overflow`] if ...\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "* [`Inner::Leaf`], as [`Outer::Wrap`], if",
                "* [`Outer::Wrap`] if"
            )),
            [
                "13:16: `check` returns [`WireError::Overflow`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`WireError::Overflow`] if ...\"",
            ]
        );
    }

    #[test]
    fn closure_value_of_a_same_file_method_returning_no_result_needs_no_bullet() {
        let source_text = concat!(
            "impl Jcb {\n",
            "    fn hook_context(&self, id: u64) -> HookContext {\n",
            "        HookContext::task(id)\n",
            "    }\n",
            "\n",
            "    /// Hits the hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Hooks::hit`]'s errors.\n",
            "    async fn hit(&self, id: u64) -> Result<(), Error> {\n",
            "        Ok(self.hooks.hit(|| self.hook_context(id)).await?)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn bullet_for_a_same_file_fn_returning_no_result_as_a_closure_value_is_stale() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "/// * [`make_context`]'s errors.\n",
            "fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(|| make_context(id))\n",
            "}\n",
            "\n",
            "fn make_context(id: u64) -> HookContext {\n",
            "    HookContext::task(id)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: \"[`make_context`]'s errors\" names a function whose errors `hit` never \
                 forwards",
            ]
        );
    }

    #[test]
    fn inherent_fns_returning_self_need_no_bullet_through_self_or_the_type_name() {
        let source_text = concat!(
            "impl HookContext {\n",
            "    fn job(job_id: u64) -> Self {\n",
            "        Self { job_id }\n",
            "    }\n",
            "\n",
            "    /// Registers the job.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Hooks::hit`]'s errors.\n",
            "    async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {\n",
            "        hooks.hit(|| Self::job(job_id)).await?;\n",
            "        hooks.hit(|| HookContext::job(job_id)).await\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn callable_parameters_declaring_no_result_output_need_no_bullet() {
        let source_text = concat!(
            "/// Runs the hooks.\n",
            "///\n",
            "/// # Type Parameters\n",
            "///\n",
            "/// * `Output` - The type of the loaded value.\n",
            "/// * `Make` - The type of the context factory.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`helper`]'s errors.\n",
            "fn run<Output, Make>(\n",
            "    make: Make,\n",
            "    build: impl FnOnce() -> HookContext,\n",
            "    notify: &dyn Fn(u64),\n",
            "    load: impl Fn() -> Output,\n",
            ") -> Result<(), Error>\n",
            "where\n",
            "    Make: FnOnce() -> HookContext, {\n",
            "    helper(|| make())?;\n",
            "    helper(|| build())?;\n",
            "    helper(|| notify(1))?;\n",
            "    helper(|| load())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "24:15: can't tell whether `load` can fail: add \"* `load`'s errors.\" if it can, \
                 or declare the closure's return type, as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn same_file_return_types_that_may_be_results_still_ask_for_a_bullet() {
        let source_text = concat!(
            "type Outcome = Result<HookContext, Error>;\n",
            "\n",
            "struct Cache<Value> {\n",
            "    value: Value,\n",
            "}\n",
            "\n",
            "impl<Value: Clone> Cache<Value> {\n",
            "    fn get(&self) -> Value {\n",
            "        self.value.clone()\n",
            "    }\n",
            "\n",
            "    /// Hits the hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`hit`]'s errors.\n",
            "    fn hit_all(&self, id: u64) -> Result<(), Error> {\n",
            "        hit(|| find_context(id))?;\n",
            "        hit(|| context_name(id))?;\n",
            "        hit(|| load_context(id))?;\n",
            "        hit(|| self.get())\n",
            "    }\n",
            "}\n",
            "\n",
            "fn find_context(id: u64) -> Option<HookContext> {\n",
            "    CONTEXTS.get(id)\n",
            "}\n",
            "\n",
            "fn context_name(id: u64) -> impl std::fmt::Display {\n",
            "    id\n",
            "}\n",
            "\n",
            "fn load_context(id: u64) -> Outcome {\n",
            "    HookContext::load(id)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "20:33: can't tell whether `find_context` can fail: add \"* [`find_context`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
                "21:33: can't tell whether `context_name` can fail: add \"* [`context_name`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
                "22:33: can't tell whether `load_context` can fail: add \"* [`load_context`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
                "23:21: can't tell whether `Self::get` can fail: add \"* [`Self::get`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
            ]
        );
    }

    #[test]
    fn unresolved_closure_value_offers_a_bullet_or_a_declared_return_type() {
        let source_text = concat!(
            "/// Registers the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {\n",
            "    Ok(hooks.hit(|| HookContext::job(job_id)).await?)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:52: can't tell whether `HookContext::job` can fail: add \"* \
                 [`HookContext::job`]'s errors.\" if it can, or declare the closure's return \
                 type, as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn bullet_for_an_unresolved_closure_value_settles_it() {
        let source_text = concat!(
            "/// Registers the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "/// * [`HookContext::job`]'s errors.\n",
            "async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {\n",
            "    Ok(hooks.hit(|| HookContext::job(job_id)).await?)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn constructor_names_are_ordinary_unresolved_calls() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(|| HookContext::new(id))?;\n",
            "    hooks.hit(|| HookContext::default())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:39: can't tell whether `HookContext::new` can fail: add \"* \
                 [`HookContext::new`]'s errors.\" if it can, or declare the closure's return \
                 type, as in `|..| -> T { .. }`, if it can't",
                "10:31: can't tell whether `HookContext::default` can fail: add \"* \
                 [`HookContext::default`]'s errors.\" if it can, or declare the closure's return \
                 type, as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn closure_of_a_constructor_asks_for_a_bullet_and_its_fn_path_for_none() {
        let source_text = concat!(
            "/// Connects.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`ConnectionPool::connect`]'s errors.\n",
            "async fn connect(endpoint: &Endpoint) -> Result<XClient, Error> {\n",
            "    ConnectionPool::connect(endpoint, |channel| { XClient::new(channel) }).await\n",
            "}\n",
            "\n",
            "/// Connects.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`ConnectionPool::connect`]'s errors.\n",
            "async fn connect_by_path(endpoint: &Endpoint) -> Result<XClient, Error> {\n",
            "    ConnectionPool::connect(endpoint, XClient::new).await\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:60: can't tell whether `XClient::new` can fail: add \"* [`XClient::new`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
            ]
        );
    }

    #[test]
    fn outer_adaptor_shapes_the_suggested_bullet_of_an_unresolved_closure_value() {
        let source_text = concat!(
            "/// Connects the client.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors, as [`Error::Retry`].\n",
            "fn connect(addr: Addr) -> Result<XClient, Error> {\n",
            "    let client = retry(|| XClient::new(addr)).map_err(Error::Retry)?;\n",
            "    Ok(client)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:68: can't tell whether `XClient::new` can fail: add \"* [`XClient::new`]'s \
                 errors, as [`Error::Retry`].\" if it can, or declare the closure's return type, \
                 as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn closure_declaring_a_non_result_return_type_has_no_exits() {
        let source_text = concat!(
            "/// Registers the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {\n",
            "    Ok(hooks.hit(|| -> HookContext { HookContext::job(job_id) }).await?)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn bullet_for_the_value_of_a_closure_declaring_no_result_is_stale() {
        let source_text = concat!(
            "/// Registers the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "/// * [`HookContext::job`]'s errors.\n",
            "async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {\n",
            "    Ok(hooks.hit(|| -> HookContext { HookContext::job(job_id) }).await?)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: \"[`HookContext::job`]'s errors\" names a function whose errors `register` \
                 never forwards",
            ]
        );
    }

    #[test]
    fn closure_declaring_a_result_keeps_its_exits() {
        let source_text = concat!(
            "/// Registers the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {\n",
            "    Ok(hooks.hit(|| -> Result<HookContext, Error> { HookContext::load(job_id)",
            " }).await?)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:87: `register` forwards errors from `HookContext::load`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`HookContext::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn same_file_fn_returning_a_result_keeps_the_ordinary_message() {
        let source_text = concat!(
            "fn load_context(id: u64) -> Result<HookContext, Error> {\n",
            "    CONTEXTS.load(id)\n",
            "}\n",
            "\n",
            "/// Runs the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "async fn run_hook(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    Ok(hooks.hit(|| load_context(id)).await?)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "13:44: `run_hook` forwards errors from `load_context`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`load_context`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn methods_on_receivers_other_than_self_are_not_resolved_by_name() {
        let source_text = concat!(
            "impl Jcb {\n",
            "    fn hook_context(&self, id: u64) -> HookContext {\n",
            "        HookContext::task(id)\n",
            "    }\n",
            "\n",
            "    /// Hits the hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Hooks::hit`]'s errors.\n",
            "    fn hit_other(&self, other: &Remote, id: u64) -> Result<(), Error> {\n",
            "        self.hooks.hit(|| other.hook_context(id))\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "14:33: can't tell whether `hook_context` can fail: add \"* \
                 [`<type>::hook_context`]'s errors.\", with the method's type or trait in place \
                 of `<type>` if it can, or declare the closure's return type, as in `|..| -> T { \
                 .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn closure_parameters_shadow_same_file_fns_for_return_types() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(|make_context| make_context(id))\n",
            "}\n",
            "\n",
            "fn make_context(id: u64) -> HookContext {\n",
            "    HookContext::task(id)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:30: can't tell whether `make_context` can fail: add \"* [`make_context`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
            ]
        );
    }

    #[test]
    fn closure_with_its_own_try_keeps_the_ordinary_message() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "/// * [`check`]'s errors.\n",
            "fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(|| {\n",
            "        check(id)?;\n",
            "        HookContext::load(id)\n",
            "    })\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:22: `hit` forwards errors from `HookContext::load`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`HookContext::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn closures_returning_errors_keep_the_ordinary_messages() {
        let source_text = concat!(
            "/// Starts the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors.\n",
            "fn start(&self, job: Job) -> Result<JobId, Error> {\n",
            "    retry(3, || {\n",
            "        if self.is_closed() {\n",
            "            return Err(Error::Closed);\n",
            "        }\n",
            "        self.client.start_job(&job).map_err(Error::Start)\n",
            "    })\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:20: `start` returns [`Error::Closed`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Error::Closed`] if ...\"",
                "13:21: `start` maps errors from `start_job` into [`Error::Start`], but \
                 `Forwarded from calls` has no bullet for it; add \"* [`<type>::start_job`]'s \
                 errors, as [`Error::Start`].\", with the method's type or trait in place of \
                 `<type>`",
            ]
        );
    }

    #[test]
    fn async_blocks_passed_to_calls_keep_the_ordinary_message() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "async fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(async move { HookContext::job(id) }).await\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:41: `hit` forwards errors from `HookContext::job`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`HookContext::job`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn same_file_fn_returning_no_result_is_no_nested_callee() {
        let source_text = concat!(
            "/// Hits the hooks.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit_all`]'s errors.\n",
            "/// * [`make_context`]'s errors.\n",
            "fn hit_all(hooks: &Hooks, ids: &[u64]) -> Result<(), Error> {\n",
            "    let contexts: Vec<HookContext> = ids.iter().map(|id|",
            " make_context(*id)).collect();\n",
            "    hooks.hit_all(contexts)\n",
            "}\n",
            "\n",
            "fn make_context(id: u64) -> HookContext {\n",
            "    HookContext::task(id)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: \"[`make_context`]'s errors\" names a function whose errors `hit_all` never \
                 forwards",
            ]
        );
    }

    #[test]
    fn let_closures_passed_by_name_follow_the_closure_value_rules() {
        let source_text = concat!(
            "impl Jcb {\n",
            "    fn hook_context(&self, id: u64) -> HookContext {\n",
            "        HookContext::task(id)\n",
            "    }\n",
            "\n",
            "    /// Hits the hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Hooks::hit`]'s errors.\n",
            "    fn hit(&self, id: u64) -> Result<(), Error> {\n",
            "        let build = || self.hook_context(id);\n",
            "        self.hooks.hit(build)?;\n",
            "        let make = || HookContext::job(id);\n",
            "        self.hooks.hit(make)?;\n",
            "        let make_task = || -> HookContext { HookContext::task(id) };\n",
            "        self.hooks.hit(make_task)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "17:29: can't tell whether `HookContext::job` can fail: add \"* \
                 [`HookContext::job`]'s errors.\" if it can, or declare the closure's return \
                 type, as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn callee_that_is_also_a_try_exit_keeps_the_ordinary_message() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    let context = HookContext::load(id)?;\n",
            "    hooks.hit(|| HookContext::load(id))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:40: `hit` forwards errors from `HookContext::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`HookContext::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn plain_values_and_handled_closures_ask_for_no_return_type() {
        let source_text = concat!(
            "/// Runs the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "/// * [`flush`]'s errors.\n",
            "fn run_hook(&self, hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(|| self.cached.clone())?;\n",
            "    hooks.hit(|| Ok(1))?;\n",
            "    hooks.hit(|| HookContext::from(id))?;\n",
            "    let outcome = hooks.hit(|| HookContext::job(id));\n",
            "    if outcome.is_err() {\n",
            "        warn(id);\n",
            "    }\n",
            "    flush()\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn async_fns_returning_no_result_are_no_exits_in_async_forms() {
        let source_text = concat!(
            "impl Jcb {\n",
            "    async fn hook_context(&self, id: u64) -> HookContext {\n",
            "        HookContext::task(id)\n",
            "    }\n",
            "\n",
            "    /// Hits the hook.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Hooks::hit`]'s errors.\n",
            "    async fn hit(&self, id: u64) -> Result<(), Error> {\n",
            "        self.hooks.hit(|| async move { self.hook_context(id).await }).await?;\n",
            "        self.hooks.hit(Box::new(|| Box::pin(self.hook_context(id)))).await?;\n",
            "        self.hooks.hit(async move { Self::hook_context(self, id).await }).await\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn closure_declaring_an_option_is_unchanged() {
        let source_text = concat!(
            "/// Hits the hook.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Hooks::hit`]'s errors.\n",
            "/// * [`HookContext::find`]'s errors.\n",
            "fn hit(hooks: &Hooks, id: u64) -> Result<(), Error> {\n",
            "    hooks.hit(|| -> Option<HookContext> { HookContext::find(id) })\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace("/// * [`HookContext::find`]'s errors.\n", "")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn unknown_mapper_leaves_a_placeholder_in_the_suggested_bullet_of_a_closure_value() {
        let source_text = concat!(
            "/// Connects the client.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors, as [`Error::Connect`].\n",
            "fn connect(addr: Addr) -> Result<XClient, Error> {\n",
            "    let client = retry(|| XClient::new(addr)).map_err(to_error)?;\n",
            "    Ok(client)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:64: can't tell whether `XClient::new` can fail: add \"* [`XClient::new`]'s \
                 errors, as [..].\", naming what the errors become in place of `[..]` if it can, \
                 or declare the closure's return type, as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn context_calls_with_other_arities_are_ordinary_method_calls() {
        let source_text = concat!(
            "impl Job {\n",
            "    fn context(&self) -> Result<Context, Error> {\n",
            "        Context::load(self.id)\n",
            "    }\n",
            "\n",
            "    /// Reads the context.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Self::context`]'s errors.\n",
            "    fn read(&self) -> Result<Context, Error> {\n",
            "        let context = self.context()?;\n",
            "        Ok(context)\n",
            "    }\n",
            "}\n",
            "\n",
            "/// Loads the record.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Traced::context`]'s errors.\n",
            "fn load_in(id: u64, tracer: &Tracer) -> Result<Record, Error> {\n",
            "    let record = load(id).context(tracer, \"load\")?;\n",
            "    Ok(record)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn same_file_context_method_in_a_closure_is_no_adaptor() {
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
    fn one_argument_context_calls_are_still_adaptors() {
        let source_text = concat!(
            "/// Loads the record.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn load_record(id: u64) -> Result<Record, Error> {\n",
            "    let record = load(id).context(\"load\")?;\n",
            "    Ok(record)\n",
            "}\n",
            "\n",
            "/// Loads the record.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn load_lazily(id: u64) -> anyhow::Result<Record> {\n",
            "    let record = load(id).with_context(|| format!(\"load {id}\"))?;\n",
            "    Ok(record)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `load_record` wraps errors from `load` in an [`anyhow::Error`], but its \
                 bullet has no `as` clause; write \"* [`load`]'s errors, as [`anyhow::Error`].\"",
            ]
        );
    }

    #[test]
    fn timed_out_task_handle_needs_the_join_error_and_the_task_bullets() {
        let source_text = concat!(
            "/// Runs the work in a task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`] if the task panics.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`timeout`]'s errors.\n",
            "/// * [`work`]'s errors.\n",
            "pub async fn run(d: Duration) -> anyhow::Result<()> {\n",
            "    let h = tokio::spawn(work());\n",
            "    timeout(d, h).await???;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn spawn_fn_bullet_of_a_timed_out_task_is_stale() {
        let source_text = concat!(
            "/// Runs the work in a task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`timeout`]'s errors.\n",
            "/// * [`tokio::spawn`]'s errors.\n",
            "pub async fn run(d: Duration) -> anyhow::Result<()> {\n",
            "    timeout(d, tokio::spawn(work())).await???;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: \"[`tokio::spawn`]'s errors\" names a function whose errors `run` never \
                 forwards",
                "10:44: `run` returns [`tokio::task::JoinError`] directly, but `Returned \
                 directly` has no bullet for it; add \"* [`tokio::task::JoinError`] if ...\"",
                "10:45: `run` forwards errors from `work`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`work`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn let_bound_join_result_under_expect_needs_no_other_bullet() {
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
    fn let_bound_join_result_needs_the_bullets_of_what_the_task_runs() {
        let source_text = concat!(
            "/// Loads the record in a task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub async fn load_in_task() -> Result<Record, Error> {\n",
            "    check()?;\n",
            "    let failure = tokio::spawn(async move { load().await });\n",
            "    let r = failure.await.unwrap();\n",
            "    r\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:45: `load_in_task` forwards errors from `load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn ok_bindings_of_a_timeout_need_the_bullets_of_what_the_future_runs() {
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
    fn ok_binding_of_a_timed_out_async_block_needs_its_callee_bullet() {
        let source_text = concat!(
            "/// Loads the record within the deadline.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if the load times out.\n",
            "pub async fn load_in_time(d: Duration) -> anyhow::Result<Record> {\n",
            "    let record = match timeout(d, async { load().await }).await {\n",
            "        Ok(r) => r?,\n",
            "        Err(_) => bail!(\"timed out\"),\n",
            "    };\n",
            "    Ok(record)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:19: `load_in_time` forwards errors from `load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn timeouts_run_by_block_on_are_traced_in_matches_and_at_question_marks() {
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
            "pub fn load_blocking(rt: &Runtime, d: Duration) -> anyhow::Result<Record> {\n",
            "    let record = match rt.block_on(timeout(d, async { load().await })) {\n",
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
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`timeout`]'s errors.\n",
            "/// * [`load`]'s errors.\n",
            "pub fn load_or_time_out(rt: &Runtime, d: Duration) -> anyhow::Result<Record> {\n",
            "    let record = rt.block_on(timeout(d, async { load().await }))??;\n",
            "    Ok(record)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn bindings_of_values_that_are_always_ok_need_no_bullet() {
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
    fn plain_block_bound_with_let_returns_its_errors_in_place() {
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
    fn plain_blocks_bound_with_let_need_the_bullets_of_their_tails() {
        let source_text = concat!(
            "/// Loads the record.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub fn load_record(id: u64) -> Result<Record, Outer> {\n",
            "    check(id)?;\n",
            "    let loaded = {\n",
            "        let key = Key::new(id);\n",
            "        load(key)\n",
            "    };\n",
            "    let record = loaded?;\n",
            "    let size: Result<u64, Inner> = { Err(Inner::B) };\n",
            "    record.resize(size?);\n",
            "    Ok(record)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "14:24: `load_record` forwards errors from `load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`load`]'s errors.\"",
                "15:38: `load_record` returns [`Inner::B`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Inner::B`] if ...\"",
            ]
        );
    }

    #[test]
    fn mutable_bindings_of_plain_blocks_keep_their_tail_bullets_stale() {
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
                "7:1: \"[`load`]'s errors\" names a function whose errors `load_record` never \
                 forwards from a call; remove the bullet, or, if a value that `load_record` \
                 forwards carries them, move the bullet under `Forwarded from values`",
            ]
        );
    }

    #[test]
    fn constructor_path_bound_with_let_builds_its_type() {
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
    fn constructor_path_bound_with_let_checks_the_head_and_the_as_clause() {
        let source_text = concat!(
            "/// Decodes the wire value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`decode`]'s errors, as [`OtherError`].\n",
            "pub fn from_wire(wire: &Wire) -> Result<Outcome, DecodeError> {\n",
            "    let to_decode_error = DecodeError::new;\n",
            "    if wire.is_empty() {\n",
            "        return Err(to_decode_error(\"empty\"));\n",
            "    }\n",
            "    decode(wire).map_err(to_decode_error)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `from_wire` maps errors from `decode` into [`DecodeError`], but its bullet \
                 says \", as [`OtherError`]\"; write \"* [`decode`]'s errors, as \
                 [`DecodeError`].\"",
                "11:16: `from_wire` returns [`DecodeError`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`DecodeError`] if ...\"",
            ]
        );
    }

    #[test]
    fn constructor_path_bound_with_let_called_at_a_question_mark_forwards_it() {
        let source_text = concat!(
            "/// Loads the record.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Store::load`]'s errors.\n",
            "pub fn load_record(id: u64) -> Result<Record, Error> {\n",
            "    let fetch = Store::load;\n",
            "    let record = fetch(id)?;\n",
            "    Ok(record)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn self_qualified_fn_path_bound_with_let_is_still_reported() {
        let source_text = concat!(
            "impl Store {\n",
            "    /// Fetches two records.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Self::load`]'s errors.\n",
            "    fn fetch_pair(&self, a: u64, b: u64) -> Result<(Record, Record), Error> {\n",
            "        let fetch = Self::load;\n",
            "        Ok((fetch(self, a)?, fetch(self, b)?))\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:13: `fetch_pair` calls `Self::load` through `fetch`, a `let` binding that \
                 `errors-doc` doesn't follow; call `Self::load` directly",
                "11:30: `fetch_pair` calls `Self::load` through `fetch`, a `let` binding that \
                 `errors-doc` doesn't follow; call `Self::load` directly",
            ]
        );
    }

    #[test]
    fn operator_errors_in_return_positions_are_documented_by_the_fns_error_type() {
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
    fn operator_error_needs_the_head_of_the_fns_error_type() {
        let source_text = concat!(
            "/// Reserves the usage.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`check`]'s errors.\n",
            "pub fn reserve(reserved: Usage, usage: Usage) -> Result<(), Usage> {\n",
            "    check(usage)?;\n",
            "    let total = reserved + usage;\n",
            "    Err(total)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:5: `reserve` returns [`Usage`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Usage`] if ...\"",
            ]
        );
    }

    #[test]
    fn an_unrelated_qualified_bullet_documents_neither_call_it_names() {
        let source_text = concat!(
            "use spider_core::JobState;\n",
            "\n",
            "use crate::storage;\n",
            "\n",
            "/// Converts a raw state.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`other::JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            "fn convert(raw: i32) -> Result<JobState, ClientError> {\n",
            "    let proto_state = storage::JobState::try_from(raw)\n",
            "        .map_err(|error| ClientError::Transport(error.to_string()))?;\n",
            "    JobState::try_from(proto_state).map_err(|error| \
             ClientError::Transport(error.to_string()))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:1: \"[`other::JobState::try_from`]'s errors\" names a function whose errors \
                 `convert` never forwards; if it documents a call that `convert` spells \
                 differently, write [`storage::JobState::try_from`] or [`JobState::try_from`]",
                "14:68: `convert` maps errors from `storage::JobState::try_from` into \
                 [`ClientError::Transport`], but `Forwarded from calls` has no bullet for it; add \
                 \"* [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].\"",
                "15:15: `convert` maps errors from `JobState::try_from` into \
                 [`ClientError::Transport`], but `Forwarded from calls` has no bullet for it; add \
                 \"* [`JobState::try_from`]'s errors, as [`ClientError::Transport`].\"",
            ]
        );
    }

    #[test]
    fn each_call_is_documented_through_the_files_imports() {
        let source_text = concat!(
            "use spider_core::JobState;\n",
            "\n",
            "use crate::storage;\n",
            "\n",
            "/// Converts a raw state.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            "/// * [`JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            "fn convert(raw: i32) -> Result<JobState, ClientError> {\n",
            "    let proto_state = storage::JobState::try_from(raw)\n",
            "        .map_err(|error| ClientError::Transport(error.to_string()))?;\n",
            "    JobState::try_from(proto_state).map_err(|error| \
             ClientError::Transport(error.to_string()))\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`JobState::try_from`]'s errors, as [`ClientError::Transport`].",
                "/// * [`spider_core::JobState::try_from`]'s errors, as \
                 [`ClientError::Transport`]."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].",
                "/// * [`crate::storage::JobState::try_from`]'s errors, as \
                 [`ClientError::Transport`]."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_imported_name_documents_only_the_call_it_resolves_to() {
        let source_text = concat!(
            "use spider_core::JobState;\n",
            "\n",
            "use crate::storage;\n",
            "\n",
            "/// Converts a raw state.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            "fn convert(raw: i32) -> Result<JobState, ClientError> {\n",
            "    let proto_state = storage::JobState::try_from(raw)\n",
            "        .map_err(|error| ClientError::Transport(error.to_string()))?;\n",
            "    JobState::try_from(proto_state).map_err(|error| \
             ClientError::Transport(error.to_string()))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "14:68: `convert` maps errors from `storage::JobState::try_from` into \
                 [`ClientError::Transport`], but `Forwarded from calls` has no bullet for it; add \
                 \"* [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].\"",
            ]
        );
    }

    #[test]
    fn a_different_path_to_a_reexported_item_is_stale_with_the_files_spelling() {
        let source_text = concat!(
            "use spider_core::JobState;\n",
            "\n",
            "use crate::storage;\n",
            "\n",
            "/// Converts a raw state.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            "/// * [`spider_core::types::JobState::try_from`]'s errors, as \
             [`ClientError::Transport`].\n",
            "fn convert(raw: i32) -> Result<JobState, ClientError> {\n",
            "    let proto_state = storage::JobState::try_from(raw)\n",
            "        .map_err(|error| ClientError::Transport(error.to_string()))?;\n",
            "    JobState::try_from(proto_state).map_err(|error| \
             ClientError::Transport(error.to_string()))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:1: \"[`spider_core::types::JobState::try_from`]'s errors\" names a function \
                 whose errors `convert` never forwards; if it documents a call that `convert` \
                 spells differently, write [`JobState::try_from`]",
                "16:15: `convert` maps errors from `JobState::try_from` into \
                 [`ClientError::Transport`], but `Forwarded from calls` has no bullet for it; add \
                 \"* [`JobState::try_from`]'s errors, as [`ClientError::Transport`].\"",
            ]
        );
    }

    #[test]
    fn a_one_segment_bullet_never_documents_an_own_call() {
        let source_text = concat!(
            "impl Store {\n",
            "    /// Reloads an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`load`]'s errors.\n",
            "    fn reload(&self, id: u64) -> Result<(), Error> {\n",
            "        Self::load(id)\n",
            "    }\n",
            "\n",
            "    /// Refreshes an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`load`]'s errors.\n",
            "    fn refresh(&self, id: u64) -> Result<(), Error> {\n",
            "        self.load(id)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:5: \"[`load`]'s errors\" names a function whose errors `reload` never \
                 forwards; if it documents a call that `reload` spells differently, write \
                 [`Self::load`]",
                "10:15: `reload` forwards errors from `Self::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Self::load`]'s errors.\"",
                "19:5: \"[`load`]'s errors\" names a function whose errors `refresh` never \
                 forwards; if it documents a call that `refresh` spells differently, write \
                 [`Self::load`]",
                "21:14: `refresh` forwards errors from `Self::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Self::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn own_calls_take_self_the_types_path_or_the_implemented_traits_path() {
        let source_text = concat!(
            "use crate::store::Loader;\n",
            "use crate::store::Store;\n",
            "\n",
            "impl Store {\n",
            "    /// Reloads an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Self::load`]'s errors.\n",
            "    fn reload(&self, id: u64) -> Result<(), Error> {\n",
            "        Self::load(id)\n",
            "    }\n",
            "\n",
            "    /// Refreshes an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Store::load`]'s errors.\n",
            "    fn refresh(&self, id: u64) -> Result<(), Error> {\n",
            "        self.load(id)\n",
            "    }\n",
            "\n",
            "    /// Resets an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`crate::store::Store::load`]'s errors.\n",
            "    fn reset(&self, id: u64) -> Result<(), Error> {\n",
            "        Store::load(id)\n",
            "    }\n",
            "}\n",
            "\n",
            "impl Loader for Store {\n",
            "    /// Runs the loader.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Loader::prepare`]'s errors.\n",
            "    /// * [`Self::finish`]'s errors.\n",
            "    fn run(&self) -> Result<(), Error> {\n",
            "        self.prepare()?;\n",
            "        Loader::finish(self)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn own_method_calls_of_a_method_the_file_defines_need_self_the_type_or_the_trait() {
        let source_text = concat!(
            "impl Store {\n",
            "    fn load(&self, id: u64) -> Result<(), Error> {\n",
            "        Ok(())\n",
            "    }\n",
            "\n",
            "    /// Reloads.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Cache::load`]'s errors.\n",
            "    fn reload(&self, id: u64) -> Result<(), Error> {\n",
            "        self.load(id)?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:5: \"[`Cache::load`]'s errors\" names a function whose errors `reload` never \
                 forwards; if it documents a call that `reload` spells differently, write \
                 [`Self::load`]",
                "14:22: `reload` forwards errors from `Self::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Self::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Cache::load`]'s errors.",
                "/// * [`load`]'s errors."
            )),
            [
                "12:5: \"[`load`]'s errors\" names a function whose errors `reload` never \
                 forwards; if it documents a call that `reload` spells differently, write \
                 [`Self::load`]",
                "14:22: `reload` forwards errors from `Self::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Self::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Cache::load`]'s errors.",
                "/// * [`Self::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Cache::load`]'s errors.",
                "/// * [`Store::load`]'s errors."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn self_method_calls_of_a_method_the_file_doesnt_define_take_any_qualified_bullet() {
        let source_text = concat!(
            "impl Client {\n",
            "    /// Sends.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Inner::send`]'s errors.\n",
            "    fn run(&self) -> Result<(), Error> {\n",
            "        self.send()?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Inner::send`]'s errors.",
                "/// * [`Self::send`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&format!("use crate::inner::Inner;\n\n{source_text}")),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Inner::send`]'s errors.",
                "/// * [`send`]'s errors."
            )),
            [
                "8:5: \"[`send`]'s errors\" names a function whose errors `run` never forwards; \
                 if it documents a call that `run` spells differently, write [`Self::send`]",
                "10:20: `run` forwards errors from `Self::send`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`Self::send`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_one_segment_bullet_never_documents_a_qualified_path_call() {
        let source_text = concat!(
            "use crate::storage::Storage;\n",
            "\n",
            "/// Loads an entry.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn load_entry(id: u64) -> Result<Entry, Error> {\n",
            "    Storage::load(id)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:1: \"[`load`]'s errors\" names a function whose errors `load_entry` never \
                 forwards; if it documents a call that `load_entry` spells differently, write \
                 [`Storage::load`]",
                "11:14: `load_entry` forwards errors from `Storage::load`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replacen("use crate::storage::Storage;\n\n", "", 1)),
            [
                "7:1: \"[`load`]'s errors\" names a function whose errors `load_entry` never \
                 forwards; if it documents a call that `load_entry` spells differently, write \
                 [`Storage::load`]",
                "9:14: `load_entry` forwards errors from `Storage::load`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_same_file_free_fn_is_documented_by_its_name_or_its_rooted_path() {
        let source_text = concat!(
            "fn load(id: u64) -> Result<(), Error> {\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Cache::load`]'s errors.\n",
            "fn run(id: u64) -> Result<(), Error> {\n",
            "    load(id)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:1: \"[`Cache::load`]'s errors\" names a function whose errors `run` never \
                 forwards; if it documents a call that `run` spells differently, write [`load`]",
                "13:13: `run` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Cache::load`]'s errors.",
                "/// * [`load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Cache::load`]'s errors.",
                "/// * [`self::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Cache::load`]'s errors.",
                "/// * [`crate::store::load`]'s errors."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn method_calls_on_other_receivers_need_a_qualified_bullet_with_any_qualifier() {
        let source_text = concat!(
            "impl Server {\n",
            "    /// Fetches an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Store::load`]'s errors.\n",
            "    fn fetch(&self, id: u64) -> Result<Entry, Error> {\n",
            "        self.store.load(id)\n",
            "    }\n",
            "\n",
            "    /// Reads an entry.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`load`]'s errors.\n",
            "    fn read(&self, id: u64) -> Result<Entry, Error> {\n",
            "        self.store.load(id)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "19:5: \"[`load`]'s errors\" names a function whose errors `read` never forwards; \
                 if it documents a call that `read` spells differently, write [`<type>::load`], \
                 with the method's type or trait in place of `<type>`",
                "21:20: `read` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`<type>::load`]'s errors.\", with the method's type or \
                 trait in place of `<type>`",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Store::load`]'s errors.",
                "/// * [`Cache::load`]'s errors."
            )),
            [
                "19:5: \"[`load`]'s errors\" names a function whose errors `read` never forwards; \
                 if it documents a call that `read` spells differently, write [`<type>::load`], \
                 with the method's type or trait in place of `<type>`",
                "21:20: `read` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`<type>::load`]'s errors.\", with the method's type or \
                 trait in place of `<type>`",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Store::load`]'s errors.",
                "/// * [`Self::load`]'s errors."
            )),
            [
                "19:5: \"[`load`]'s errors\" names a function whose errors `read` never forwards; \
                 if it documents a call that `read` spells differently, write [`<type>::load`], \
                 with the method's type or trait in place of `<type>`",
                "21:20: `read` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`<type>::load`]'s errors.\", with the method's type or \
                 trait in place of `<type>`",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Store::load`]'s errors.",
                "/// * [`crate::store::Store::load`]'s errors."
            )),
            [
                "19:5: \"[`load`]'s errors\" names a function whose errors `read` never forwards; \
                 if it documents a call that `read` spells differently, write [`<type>::load`], \
                 with the method's type or trait in place of `<type>`",
                "21:20: `read` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`<type>::load`]'s errors.\", with the method's type or \
                 trait in place of `<type>`",
            ]
        );
    }

    #[test]
    fn the_last_method_of_a_chain_needs_a_qualified_bullet() {
        let source_text = concat!(
            "/// Finds.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Find::with_options`]'s errors.\n",
            "async fn find(&self, filter: Filter) -> Result<(), Error> {\n",
            "    self.collection.find(filter).with_options(None).await?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Find::with_options`]'s errors.",
                "/// * [`with_options`]'s errors."
            )),
            [
                "7:1: \"[`with_options`]'s errors\" names a function whose errors `find` never \
                 forwards; if it documents a call that `find` spells differently, write \
                 [`<type>::with_options`], with the method's type or trait in place of `<type>`",
                "9:58: `find` forwards errors from `with_options`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`<type>::with_options`]'s errors.\", with the \
                 method's type or trait in place of `<type>`",
            ]
        );
    }

    #[test]
    fn globs_prelude_names_and_type_parameters_fall_back_to_qualifier_matching() {
        let source_text = concat!(
            "use serde::Deserialize;\n",
            "\n",
            "use crate::storage::*;\n",
            "\n",
            "/// Decodes a frame.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`serde::de::Error::custom`] if the frame is empty.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`storage::load_all`]'s errors.\n",
            "/// * [`std::string::String::from_utf8`]'s errors.\n",
            "/// * [`Parse::parse`]'s errors.\n",
            "fn decode<'de, D: serde::Deserializer<'de>, T: Parse>(bytes: Vec<u8>) -> Result<T, \
             D::Error> {\n",
            "    if bytes.is_empty() {\n",
            "        return Err(D::Error::custom(\"empty frame\"));\n",
            "    }\n",
            "    load_all(&bytes)?;\n",
            "    let text = String::from_utf8(bytes)?;\n",
            "    T::parse(&text)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn paths_through_an_associated_type_of_a_type_parameter_fall_back() {
        let source_text = concat!(
            "/// Decodes.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`codec::Codec::decode`]'s errors.\n",
            "fn decode<C: Config>(bytes: &[u8]) -> Result<Frame, Error> {\n",
            "    let frame = C::Codec::decode(bytes)?;\n",
            "    Ok(frame)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`codec::Codec::decode`]'s errors.",
                "/// * [`decode`]'s errors."
            )),
            [
                "7:1: \"[`decode`]'s errors\" names a function whose errors `decode` never \
                 forwards; if it documents a call that `decode` spells differently, write \
                 [`C::Codec::decode`]",
                "9:40: `decode` forwards errors from `C::Codec::decode`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`C::Codec::decode`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_leading_crate_is_dropped_on_both_sides() {
        let source_text = concat!(
            "use crate::storage;\n",
            "\n",
            "/// Loads an entry.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`crate::storage::load`]'s errors.\n",
            "/// * [`check`]'s errors.\n",
            "fn load_checked(id: u64) -> Result<Entry, Error> {\n",
            "    check(id)?;\n",
            "    storage::load(id)\n",
            "}\n",
            "\n",
            "/// Checks an id.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Invalid`] if the id is zero.\n",
            "fn check(id: u64) -> Result<(), Error> {\n",
            "    if id == 0 {\n",
            "        return Err(Error::Invalid);\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`crate::storage::load`]'s errors.",
                "/// * [`storage::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace("storage::load(id)", "crate::storage::load(id)")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_super_import_accepts_the_rooted_absolute_path() {
        let source_text = concat!(
            "use super::storage::Storage;\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`crate::db::storage::Storage::load`]'s errors.\n",
            "fn run(id: u64) -> Result<(), Error> {\n",
            "    Storage::load(id)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`crate::db::storage::Storage::load`]'s errors.",
                "/// * [`super::storage::Storage::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`crate::db::storage::Storage::load`]'s errors.",
                "/// * [`storage::Storage::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`crate::db::storage::Storage::load`]'s errors.",
                "/// * [`Storage::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`crate::db::storage::Storage::load`]'s errors.",
                "/// * [`db::Storage::load`]'s errors."
            )),
            [
                "9:1: \"[`db::Storage::load`]'s errors\" names a function whose errors `run` \
                 never forwards; if it documents a call that `run` spells differently, write \
                 [`Storage::load`]",
                "11:22: `run` forwards errors from `Storage::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn use_items_are_resolved_per_inline_module() {
        let source_text = concat!(
            "use crate::a::load;\n",
            "\n",
            "mod inner {\n",
            "    use crate::b::load;\n",
            "\n",
            "    /// Runs.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`a::load`]'s errors.\n",
            "    fn run(id: u64) -> Result<(), Error> {\n",
            "        load(id)?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:5: \"[`a::load`]'s errors\" names a function whose errors `run` never \
                 forwards; if it documents a call that `run` spells differently, write [`load`]",
                "14:17: `run` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(
                &source_text.replace("/// * [`a::load`]'s errors.", "/// * [`load`]'s errors.")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(
                &source_text.replace("/// * [`a::load`]'s errors.", "/// * [`b::load`]'s errors.")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`a::load`]'s errors.",
                "/// * [`crate::b::load`]'s errors."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn renamed_imports_and_super_globs_resolve_on_both_sides() {
        let source_text = concat!(
            "use spider_core::JobState as CoreState;\n",
            "\n",
            "/// Converts a raw state.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`spider_core::JobState::try_from`]'s errors.\n",
            "fn convert(raw: i32) -> Result<CoreState, Error> {\n",
            "    CoreState::try_from(raw)\n",
            "}\n",
            "\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    use super::*;\n",
            "\n",
            "    /// Converts a known state.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`CoreState::try_from`]'s errors.\n",
            "    /// * [`convert`]'s errors.\n",
            "    fn convert_known() -> Result<CoreState, Error> {\n",
            "        CoreState::try_from(1)?;\n",
            "        convert(1)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`spider_core::JobState::try_from`]'s errors.",
                "/// * [`other::JobState::try_from`]'s errors."
            )),
            [
                "9:1: \"[`other::JobState::try_from`]'s errors\" names a function whose errors \
                 `convert` never forwards; if it documents a call that `convert` spells \
                 differently, write [`CoreState::try_from`]",
                "11:16: `convert` forwards errors from `CoreState::try_from`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`CoreState::try_from`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn calls_in_passed_closures_and_spawned_tasks_are_resolved_like_any_call() {
        let source_text = concat!(
            "use crate::storage::Storage;\n",
            "\n",
            "/// Loads an entry with retries.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors.\n",
            "/// * [`load`]'s errors.\n",
            "fn load_with_retries(id: u64) -> Result<Entry, Error> {\n",
            "    retry(|| Storage::load(id))\n",
            "}\n",
            "\n",
            "/// Loads an entry in a task.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`], as [`Error::TaskJoin`], if the task panics.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "async fn load_in_task(id: u64) -> Result<Entry, Error> {\n",
            "    let handle = tokio::spawn(async move { Storage::load(id) });\n",
            "    handle.await.map_err(Error::TaskJoin)?\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:1: \"[`load`]'s errors\" names a function whose errors `load_with_retries` \
                 never forwards; if it documents a call that `load_with_retries` spells \
                 differently, write [`Storage::load`]",
                "12:23: can't tell whether `Storage::load` can fail: add \"* [`Storage::load`]'s \
                 errors.\" if it can, or declare the closure's return type, as in `|..| -> T { .. \
                 }`, if it can't",
                "25:1: \"[`load`]'s errors\" names a function whose errors `load_in_task` never \
                 forwards; if it documents a call that `load_in_task` spells differently, write \
                 [`Storage::load`]",
                "27:53: `load_in_task` forwards errors from `Storage::load`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`load`]'s errors.",
                "/// * [`Storage::load`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`load`]'s errors.",
                "/// * [`crate::storage::Storage::load`]'s errors."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_second_pass_and_macro_callees_still_match() {
        let source_text = concat!(
            "use std::fmt::Write;\n",
            "\n",
            "use spider_utils::config::YamlConfig;\n",
            "\n",
            "/// Loads the server config.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`YamlConfig::from_yaml_file`]'s errors.\n",
            "/// * [`write!`]'s errors.\n",
            "fn load_config(path: &Path, log: &mut String) -> Result<ServerConfig, Error> {\n",
            "    write!(log, \"loading\")?;\n",
            "    ServerConfig::from_yaml_file(path)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn query_builder_qualifiers_are_still_checked() {
        let source_text = concat!(
            "/// Counts the jobs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`sqlx::query::Query::fetch_one`]'s errors.\n",
            "async fn count(&self, id: u64) -> Result<i64, Error> {\n",
            "    let count = sqlx::query_scalar(SQL).bind(id).fetch_one(&self.pool).await?;\n",
            "    Ok(count)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`sqlx::query::Query::fetch_one`]'s errors\" names a function whose \
                 errors `count` never forwards; if it documents a call that `count` spells \
                 differently, write [`QueryScalar::fetch_one`]",
                "9:77: `count` forwards errors from `QueryScalar::fetch_one`, but `Forwarded from \
                 calls` has no bullet for it; add \"* [`QueryScalar::fetch_one`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`sqlx::query::Query::fetch_one`]'s errors.",
                "/// * [`sqlx::query::QueryScalar::fetch_one`]'s errors."
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`sqlx::query::Query::fetch_one`]'s errors.",
                "/// * [`QueryScalar::fetch_one`]'s errors."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn wrong_qualifiers_on_unresolved_calls_are_missing_and_stale_with_the_hint() {
        let source_text = concat!(
            "/// Writes.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write!`]'s errors.\n",
            "/// * `callback`'s errors.\n",
            "/// * [`Cache::load`]'s errors.\n",
            "fn emit(out: &mut String, callback: impl Fn() -> Result<(), Error>) -> Result<(), \
             Error> {\n",
            "    write!(out, \"x\")?;\n",
            "    callback()?;\n",
            "    Storage::load()?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:1: \"[`Cache::load`]'s errors\" names a function whose errors `emit` never \
                 forwards; if it documents a call that `emit` spells differently, write \
                 [`Storage::load`]",
                "13:20: `emit` forwards errors from `Storage::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&format!("use crate::storage::Storage;\n\n{source_text}")),
            [
                "11:1: \"[`Cache::load`]'s errors\" names a function whose errors `emit` never \
                 forwards; if it documents a call that `emit` spells differently, write \
                 [`Storage::load`]",
                "15:20: `emit` forwards errors from `Storage::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_stale_bullet_without_a_same_named_call_gets_no_hint() {
        let source_text = concat!(
            "impl Runner {\n",
            "    /// Runs the job.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`Self::plan_events`]'s errors.\n",
            "    fn run(&self, job: Job) -> Result<(), Error> {\n",
            "        if let Some(events) = self.plan_events(&job) {\n",
            "            self.queue.push(events);\n",
            "        }\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:5: \"[`Self::plan_events`]'s errors\" names a function whose errors `run` \
                 never forwards",
            ]
        );
    }

    #[test]
    fn function_heads_pair_with_calls_through_resolution() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Storage::load`] if the entry is missing.\n",
            "fn run(&self) -> Result<(), Error> {\n",
            "    Storage::load()?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Storage::load`] names a function whose errors `run` forwards rather than \
                 an error; replace the bullet with \"* [`Storage::load`]'s errors.\" under \
                 `Forwarded from calls`",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Storage::load`] if the entry is missing.",
                "/// * [`Cache::load`] if the entry is missing."
            )),
            [
                "7:1: [`Cache::load`] is documented under `Returned directly`, but `run` never \
                 returns it directly; remove the bullet, or document the call that returns it \
                 under `Forwarded from calls`",
                "9:20: `run` forwards errors from `Storage::load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`Storage::load`] if the entry is missing.",
                "/// * [`load`] if the entry is missing."
            )),
            [
                "9:20: `run` forwards errors from `Storage::load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&format!("use crate::storage::Storage;\n\n{source_text}")),
            [
                "9:1: [`Storage::load`] names a function whose errors `run` forwards rather than \
                 an error; replace the bullet with \"* [`Storage::load`]'s errors.\" under \
                 `Forwarded from calls`",
            ]
        );
    }

    #[test]
    fn stale_call_bullets_suggest_the_spellings_of_unpaired_same_named_calls() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn run(&self) -> Result<(), Error> {\n",
            "    let other = async { self.inner.load().await?; Ok::<_, Error>(()) };\n",
            "    drop(other);\n",
            "    Storage::load()?;\n",
            "    Cache::load()?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`load`]'s errors\" names a function whose errors `run` never forwards; \
                 if it documents a call that `run` spells differently, write [`Storage::load`] or \
                 [`Cache::load`] or [`<type>::load`], with the method's type or trait in place of \
                 `<type>`",
                "11:20: `run` forwards errors from `Storage::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
                "12:18: `run` forwards errors from `Cache::load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`Cache::load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "/// * [`load`]'s errors.",
                "/// * [`Storage::load`]'s errors."
            )),
            [
                "12:18: `run` forwards errors from `Cache::load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`Cache::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn nested_callees_are_suggested_after_the_obligations_in_the_order_of_their_spellings() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn run(&self) -> Result<(), Error> {\n",
            "    let pending = async { Storage::load().await?; Ok::<_, Error>(()) };\n",
            "    let other = async { self.inner.load().await?; Ok::<_, Error>(()) };\n",
            "    drop((pending, other));\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`load`]'s errors\" names a function whose errors `run` never forwards; \
                 if it documents a call that `run` spells differently, write [`<type>::load`] or \
                 [`Storage::load`], with the method's type or trait in place of `<type>`",
            ]
        );
    }

    #[test]
    fn spelling_hints_follow_the_opaque_site_advice() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn run(&self, res: Result<(), Error>) -> Result<(), Error> {\n",
            "    res?;\n",
            "    Storage::load()?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`load`]'s errors\" names a function whose errors `run` never forwards \
                 from a call; remove the bullet, or, if a value that `run` forwards carries them, \
                 move the bullet under `Forwarded from values`; if it documents a call that `run` \
                 spells differently, write [`Storage::load`]",
                "10:20: `run` forwards errors from `Storage::load`, but `Forwarded from calls` \
                 has no bullet for it; add \"* [`Storage::load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn type_placeholders_come_before_the_as_placeholder_hint() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn run(&self) -> Result<(), Error> {\n",
            "    self.store.load().map_err(|error| self.wrap(error))?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`load`]'s errors\" names a function whose errors `run` never forwards; \
                 if it documents a call that `run` spells differently, write [`<type>::load`], \
                 with the method's type or trait in place of `<type>`",
                "9:56: `run` maps errors from `load` with a closure, which `errors-doc` can't \
                 resolve, but `Forwarded from calls` has no bullet for it; add \"* \
                 [`<type>::load`]'s errors, as [..].\", with the method's type or trait in place \
                 of `<type>`, naming what the errors become in place of `[..]`",
            ]
        );
    }

    #[test]
    fn variants_with_plain_data_are_documented_by_the_variant() {
        let source_text = concat!(
            "/// Appends a payload part.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`WireError::Overflow`] if the part is longer than `u32::MAX` bytes.\n",
            "pub fn append(n: usize) -> Result<u32, WireError> {\n",
            "    if n > u32::MAX as usize {\n",
            "        return Err(WireError::Overflow(String::new()));\n",
            "    }\n",
            "    Ok(0)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn the_string_workaround_bullet_is_a_mismatch() {
        let source_text = concat!(
            "/// Appends a payload part.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`String`], as [`WireError::Overflow`], if the part is too long.\n",
            "pub fn append(n: usize) -> Result<u32, WireError> {\n",
            "    if n > u32::MAX as usize {\n",
            "        return Err(WireError::Overflow(String::new()));\n",
            "    }\n",
            "    Ok(0)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `append` returns [`WireError::Overflow`] directly without converting it, \
                 but its bullet names [`String`] and says \", as [`WireError::Overflow`]\"; name \
                 the error by its outermost constructor, as \"* [`WireError::Overflow`] if ...\"",
            ]
        );
    }

    #[test]
    fn every_direct_site_is_documented_by_the_outer_variant() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if x.\n",
            "pub fn sites(kind: Kind, opt: Option<u32>) -> Result<u32, Outer> {\n",
            "    if kind.is_a() {\n",
            "        return Err(Outer::V(Inner::X));\n",
            "    }\n",
            "    if kind.is_b() {\n",
            "        Err(Outer::V(Inner::X))?;\n",
            "    }\n",
            "    let a = opt.ok_or(Outer::V(Inner::X))?;\n",
            "    let b = opt.ok_or_else(|| Outer::V(Inner::X))?;\n",
            "    let wrapped = || Outer::V(Inner::X);\n",
            "    if a > b {\n",
            "        return Err(wrapped());\n",
            "    }\n",
            "    match kind {\n",
            "        Kind::A => Ok(a),\n",
            "        Kind::B => Err(Outer::V(Inner::X)),\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn an_inner_first_bullet_is_one_mismatch_for_all_sites() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`], if x.\n",
            "pub fn sites(kind: Kind, opt: Option<u32>) -> Result<u32, Outer> {\n",
            "    if kind.is_a() {\n",
            "        return Err(Outer::V(Inner::X));\n",
            "    }\n",
            "    if kind.is_b() {\n",
            "        Err(Outer::V(Inner::X))?;\n",
            "    }\n",
            "    let a = opt.ok_or(Outer::V(Inner::X))?;\n",
            "    let b = opt.ok_or_else(|| Outer::V(Inner::X))?;\n",
            "    let wrapped = || Outer::V(Inner::X);\n",
            "    if a > b {\n",
            "        return Err(wrapped());\n",
            "    }\n",
            "    match kind {\n",
            "        Kind::A => Ok(a),\n",
            "        Kind::B => Err(Outer::V(Inner::X)),\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `sites` returns [`Outer::V`] directly without converting it, but its bullet \
                 names [`Inner::X`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn undocumented_sites_each_ask_for_the_outer_variant_without_as() {
        let source_text = concat!(
            "/// Does things.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::A`] if a.\n",
            "fn everywhere(kind: Kind, opt: Option<u32>, other: Option<u32>) -> Result<(), Outer> \
             {\n",
            "    let too_large = || Outer::F(String::new());\n",
            "    if kind.is_a() {\n",
            "        return Err(Outer::A(Inner::X));\n",
            "    }\n",
            "    if kind.is_b() {\n",
            "        Err(Outer::B(String::new()))?;\n",
            "    }\n",
            "    opt.ok_or(Outer::C(String::new()))?;\n",
            "    other.ok_or_else(|| Outer::D(String::new()))?;\n",
            "    if kind.is_f() {\n",
            "        return Err(too_large());\n",
            "    }\n",
            "    match kind {\n",
            "        Kind::E => Err(Outer::E(String::new())),\n",
            "        _ => Ok(()),\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "14:9: `everywhere` returns [`Outer::B`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::B`] if ...\"",
                "16:9: `everywhere` returns [`Outer::C`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::C`] if ...\"",
                "17:11: `everywhere` returns [`Outer::D`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Outer::D`] if ...\"",
                "19:16: `everywhere` returns [`Outer::F`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Outer::F`] if ...\"",
                "22:20: `everywhere` returns [`Outer::E`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Outer::E`] if ...\"",
            ]
        );
    }

    #[test]
    fn nested_wrappers_are_named_by_the_outermost_variant() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`A::V`] if x.\n",
            "pub fn nested() -> Result<u32, A> {\n",
            "    Err(A::V(B::W(C::X)))\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`C::X`], as [`A::V`], if x.\n",
            "pub fn nested_old() -> Result<u32, A> {\n",
            "    Err(A::V(B::W(C::X)))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "18:1: `nested_old` returns [`A::V`] directly without converting it, but its \
                 bullet names [`C::X`] and says \", as [`A::V`]\"; name the error by its \
                 outermost constructor, as \"* [`A::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn a_trailing_conversion_converts_the_outermost_constructor() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`CacheError::Internal`], as [`StorageServerError`], if x.\n",
            "pub fn evict() -> Result<u32, StorageServerError> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`CacheError::Internal`], as [`StorageServerError::Cache`], if x.\n",
            "pub fn evict_variant() -> Result<u32, StorageServerError> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn an_inner_first_bullet_under_a_trailing_conversion_keeps_the_conversion() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`InternalError::X`], as [`CacheError::Internal`], if x.\n",
            "pub fn evict() -> Result<u32, StorageServerError> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `evict` returns [`CacheError::Internal`] directly, converted into \
                 [`StorageServerError`], but its bullet names [`InternalError::X`] and says \", \
                 as [`CacheError::Internal`]\"; name the error by its outermost constructor, as \
                 \"* [`CacheError::Internal`], as [`StorageServerError`], if ...\"",
            ]
        );
    }

    #[test]
    fn an_explicit_conversion_of_the_outermost_constructor_needs_its_as_clause() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`CacheError::Internal`] if x.\n",
            "pub fn evict() -> Result<u32, StorageServerError> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `evict` returns [`CacheError::Internal`] directly, converted into \
                 [`StorageServerError`], but its bullet has no `as` clause; write \"* \
                 [`CacheError::Internal`], as [`StorageServerError`], if ...\"",
            ]
        );
    }

    #[test]
    fn wrapping_in_a_variant_takes_no_as_clause() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`], as [`Outer`], if x.\n",
            "pub fn tail() -> Result<u32, Outer> {\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `tail` returns [`Outer::V`] directly without converting it, but its bullet \
                 says \", as [`Outer`]\"; write \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn conversions_and_bindings_in_arguments_are_not_followed() {
        let source_text = concat!(
            "/// Converts inside.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if x.\n",
            "fn inside() -> Result<(), Outer> {\n",
            "    Err(Outer::V(Inner::X.into()))\n",
            "}\n",
            "\n",
            "/// Binds.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if x.\n",
            "fn bound() -> Result<(), Outer> {\n",
            "    let cause = Inner::X;\n",
            "    Err(Outer::V(cause))\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn a_bare_inner_head_leaves_the_outer_variant_missing() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`] if x.\n",
            "pub fn tail() -> Result<u32, Outer> {\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Inner::X`] names data of [`Outer::V`], which is the head of the error \
                 that `tail` builds; remove the bullet",
                "9:5: `tail` returns [`Outer::V`] directly, but `Returned directly` has no bullet \
                 for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn same_file_from_conversions_of_a_wrapping_variant_keep_their_handling() {
        let source_text = concat!(
            "pub enum Error {\n",
            "    Cache(#[from] CacheError),\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Cache`] if x.\n",
            "pub fn converted() -> Result<u32, Error> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`CacheError::Internal`] if x.\n",
            "pub fn written() -> Result<u32, Error> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`InternalError::X`], as [`CacheError::Internal`], if x.\n",
            "pub fn old() -> Result<u32, Error> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "33:1: `old` returns [`Error::Cache`] directly, converted from \
                 [`CacheError::Internal`] by a `From` conversion of this file, which needs no \
                 `as`, but its bullet names [`InternalError::X`] and says \", as \
                 [`CacheError::Internal`]\"; name the error by its outermost constructor, as \"* \
                 [`Error::Cache`] if ...\"",
            ]
        );
    }

    #[test]
    fn a_leftover_inner_first_bullet_beside_a_correct_one_is_reported() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if x.\n",
            "/// * [`Inner::Y`], as [`Outer::V`], if y.\n",
            "pub fn half(c: bool) -> Result<u32, Outer> {\n",
            "    if c {\n",
            "        return Err(Outer::V(Inner::X));\n",
            "    }\n",
            "    Err(Outer::V(Inner::Y))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: `half` returns [`Outer::V`] directly without converting it, but its bullet \
                 names [`Inner::Y`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn bullets_may_share_a_head_and_name_the_cause_in_free_text() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if the state is missing, with [`Inner::X`] as its cause.\n",
            "/// * [`Outer::V`] if the state is stale, with [`Inner::Y`] as its cause.\n",
            "pub fn load(c: bool) -> Result<u32, Outer> {\n",
            "    if c {\n",
            "        return Err(Outer::V(Inner::X));\n",
            "    }\n",
            "    Err(Outer::V(Inner::Y))\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn a_bare_inner_head_beside_a_mapper_is_reported_as_data_of_its_target() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::A`] if bad.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Outer::V`].\n",
            "pub fn head(n: usize) -> Result<u32, Outer> {\n",
            "    load(n).map_err(|_| Outer::V(Inner::A))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Inner::A`] names data of [`Outer::V`], which is the head of the error \
                 that `head` builds; remove the bullet",
            ]
        );
    }

    #[test]
    fn closure_errors_mapped_by_the_call_are_named_by_their_outermost_constructor() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Error::A`], if x.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`retry`]'s errors, as [`Error::A`].\n",
            "pub fn closure() -> Result<(), Error> {\n",
            "    retry(|| Err(Outer::V(Inner::X))).map_err(Error::A)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Inner::X`] names data of [`Outer::V`], which is the head of the error \
                 that `closure` builds; remove the bullet",
                "13:14: `closure` returns [`Outer::V`] directly, mapped into [`Error::A`], but \
                 `Returned directly` has no bullet for it; add \"* [`Outer::V`], as [`Error::A`], \
                 if ...\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "[`Inner::X`], as [`Error::A`], if x.",
                "[`Outer::V`], as [`Error::A`], if x."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn constructor_calls_and_struct_literals_are_heads_whatever_their_arguments() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Detail`], as [`Outer::V`], if x.\n",
            "/// * [`Outer::S`] if y.\n",
            "/// * [`Status`] if z.\n",
            "pub fn ctor(c: bool, d: bool) -> Result<u32, Outer> {\n",
            "    if c {\n",
            "        return Err(Outer::V(Detail::new(1)));\n",
            "    }\n",
            "    if d {\n",
            "        return Err(Status::internal(Inner::X));\n",
            "    }\n",
            "    Err(Outer::S { cause: Inner::X })\n",
            "}\n",
            "\n",
            "impl Status {\n",
            "    fn internal(cause: Inner) -> Self {\n",
            "        Self(cause)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `ctor` returns [`Outer::V`] directly without converting it, but its bullet \
                 names [`Detail`] and says \", as [`Outer::V`]\"; name the error by its outermost \
                 constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn error_factories_build_the_outermost_variant() {
        let source_text = concat!(
            "/// Checks.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`], if `opt` is empty.\n",
            "fn check(opt: Option<u32>) -> Result<u32, Outer> {\n",
            "    let wrapped = || Outer::V(Inner::X);\n",
            "    opt.ok_or_else(wrapped)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `check` returns [`Outer::V`] directly without converting it, but its bullet \
                 names [`Inner::X`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
        assert_eq!(
            checked(&source_text.replace(
                "[`Inner::X`], as [`Outer::V`], if `opt` is empty.",
                "[`Outer::V`] if `opt` is empty."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn explicit_conversions_paired_inner_heads_join_errors_and_mappers_are_unchanged() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer`], if x.\n",
            "pub fn from() -> Result<u32, Outer> {\n",
            "    Err(Outer::from(Inner::X))\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`], as [`Box`], if x.\n",
            "pub fn boxed() -> Result<u32, Box<dyn std::error::Error>> {\n",
            "    Err(Box::new(Outer::V(Inner::X)))\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`], as [`Outer::V`], if the task panics.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`work`]'s errors.\n",
            "pub async fn join() -> Result<u32, Outer> {\n",
            "    let handle = tokio::spawn(work());\n",
            "    handle.await.map_err(|_| Outer::V(Inner::X))?\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Outer::V`].\n",
            "pub fn mapped(n: usize) -> Result<u32, Outer> {\n",
            "    load(n).map_err(|_| Outer::V(Inner::A))\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if x.\n",
            "/// * [`Inner::X`] if y.\n",
            "pub fn both(c: bool) -> Result<u32, Outer> {\n",
            "    if c {\n",
            "        return Err(Inner::X.into());\n",
            "    }\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "57:1: `both` returns [`Inner::X`] directly, converted into [`Outer`], but its \
                 bullet has no `as` clause; write \"* [`Inner::X`], as [`Outer`], if ...\"",
            ]
        );
    }

    #[test]
    fn builder_helpers_build_the_outermost_variant() {
        let source_text = concat!(
            "fn invalid() -> Outer {\n",
            "    Outer::V(Inner::X)\n",
            "}\n",
            "\n",
            "/// Helps.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::V`] if x.\n",
            "fn helped() -> Result<(), Outer> {\n",
            "    Err(invalid())\n",
            "}\n",
            "\n",
            "/// Helps.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`], if x.\n",
            "fn helped_old() -> Result<(), Outer> {\n",
            "    Err(invalid())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "22:1: `helped_old` returns [`Outer::V`] directly without converting it, but its \
                 bullet names [`Inner::X`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn mapper_targets_and_err_arms_are_named_by_the_outermost_variant() {
        let source_text = concat!(
            "/// Converts the length.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`u32::try_from`]'s errors, as [`Detail`].\n",
            "pub fn wire_length(n: usize) -> Result<u32, WireError> {\n",
            "    u32::try_from(n).map_err(|e| WireError::Overflow(Detail::new(e)))\n",
            "}\n",
            "\n",
            "/// Maps.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Outer::V`].\n",
            "fn arm() -> Result<u32, Outer> {\n",
            "    match load() {\n",
            "        Ok(v) => Ok(v),\n",
            "        Err(e) => Err(Outer::V(Detail::new(e))),\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `wire_length` maps errors from `u32::try_from` into \
                 [`WireError::Overflow`], but its bullet says \", as [`Detail`]\"; write \"* \
                 [`u32::try_from`]'s errors, as [`WireError::Overflow`].\"",
            ]
        );
    }

    #[test]
    fn an_inner_first_bullet_naming_two_built_variants_is_reported_for_each() {
        let source_text = concat!(
            "/// Picks.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::A`] or [`Outer::B`], if x.\n",
            "fn pick(a: bool) -> Result<(), Outer> {\n",
            "    if a {\n",
            "        return Err(Outer::A(Inner::X));\n",
            "    }\n",
            "    Err(Outer::B(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `pick` returns [`Outer::A`] directly without converting it, but its bullet \
                 names [`Inner::X`] and says \", as [`Outer::A`] or [`Outer::B`]\"; name the \
                 error by its outermost constructor, as \"* [`Outer::A`] if ...\"",
                "7:1: `pick` returns [`Outer::B`] directly without converting it, but its bullet \
                 names [`Inner::X`] and says \", as [`Outer::A`] or [`Outer::B`]\"; name the \
                 error by its outermost constructor, as \"* [`Outer::B`] if ...\"",
            ]
        );
    }

    #[test]
    fn an_inner_first_bullet_under_forwarded_from_calls_is_only_misplaced() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`], if x.\n",
            "pub fn subject() -> Result<(), Outer> {\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Inner::X`] documents an error rather than a forwarded call; move it to \
                 `Returned directly`",
                "9:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn a_malformed_inner_first_bullet_gets_only_its_format_finding() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`] or `Other`, if x.\n",
            "pub fn subject() -> Result<(), Outer> {\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: name each `as` target with an intra-doc link, such as \", as \
                 [`Error::Sql`]\"",
                "9:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn an_inner_first_bullet_paired_with_another_error_documents_it() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`], if x.\n",
            "pub fn subject(c: bool) -> Result<(), Outer> {\n",
            "    if c {\n",
            "        return Err(Inner::X.into());\n",
            "    }\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn a_bullet_for_a_helper_error_is_not_inner_first() {
        let source_text = concat!(
            "fn db_error() -> db::Error {\n",
            "    make()\n",
            "}\n",
            "\n",
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`db::Error::Io`], as [`Outer::V`], if x.\n",
            "/// * [`Outer::V`] if y.\n",
            "pub fn subject(c: bool) -> Result<(), db::Error> {\n",
            "    if c {\n",
            "        return Err(db_error());\n",
            "    }\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn a_head_paired_with_a_mapped_target_is_not_inner_first() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::A`], as [`Outer::V`], if x.\n",
            "pub fn subject() -> Result<(), Outer> {\n",
            "    load().map_err(|_| Error::A)?;\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Error::A`] is what `subject` maps `load`'s errors into; replace the \
                 bullet with \"* [`load`]'s errors, as [`Error::A`].\" under `Forwarded from \
                 calls`",
                "10:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn a_head_naming_a_forwarded_function_is_not_inner_first() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`load`], as [`Outer::V`], if x.\n",
            "pub fn subject() -> Result<(), Outer> {\n",
            "    load()?;\n",
            "    Err(Outer::V(Inner::X))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`load`] names a function whose errors `subject` forwards rather than an \
                 error; replace the bullet with \"* [`load`]'s errors.\" under `Forwarded from \
                 calls`",
                "10:5: `subject` returns [`Outer::V`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn an_inner_first_bullet_under_a_conversion_into_an_unknown_type_gets_a_placeholder() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Mid::W`], if x.\n",
            "pub fn subject() -> DbResult<()> {\n",
            "    Err(Mid::W(Inner::X).into())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `subject` returns [`Mid::W`] directly, converted into an error type that \
                 `errors-doc` can't name, but its bullet names [`Inner::X`] and says \", as \
                 [`Mid::W`]\"; name the error by its outermost constructor, as \"* [`Mid::W`], as \
                 [..], if ...\", naming what the errors become in place of `[..]`",
            ]
        );
    }

    #[test]
    fn two_inner_first_bullets_for_one_variant_are_each_reported() {
        let source_text = concat!(
            "/// Does.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::X`], as [`Outer::V`], if x.\n",
            "/// * [`Inner::Y`], as [`Outer::V`], if y.\n",
            "pub fn subject(c: bool) -> Result<(), Outer> {\n",
            "    if c {\n",
            "        return Err(Outer::V(Inner::X));\n",
            "    }\n",
            "    Err(Outer::V(Inner::Y))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `subject` returns [`Outer::V`] directly without converting it, but its \
                 bullet names [`Inner::X`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
                "8:1: `subject` returns [`Outer::V`] directly without converting it, but its \
                 bullet names [`Inner::Y`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn an_inner_head_beside_the_outer_one_is_reported_as_data() {
        let body =
            "    if empty {\n        return Err(Outer::State(Inner::Missing));\n    }\n    Ok(())";
        assert_eq!(
            checked(&loader(
                &STATE_BULLETS,
                &[],
                "empty: bool",
                "Result<(), Outer>",
                body
            )),
            [INNER_MISSING_DATA]
        );
        assert_eq!(
            checked(&loader(
                &STATE_BULLETS[1..],
                &[],
                "empty: bool",
                "Result<(), Outer>",
                body
            )),
            [
                "7:1: [`Inner::Missing`] names data of [`Outer::State`], which is the head of the \
                 error that `load` builds; remove the bullet",
                "10:16: `load` returns [`Outer::State`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Outer::State`] if ...\"",
            ]
        );
    }

    #[test]
    fn data_is_reported_at_every_position_that_builds_an_error() {
        for body in [
            "    let _ = (empty, x);\n    Err(Outer::State(Inner::Missing))",
            "    if empty {\n        Err(Outer::State(Inner::Missing))?;\n    }\n    Ok(())",
            "    match load_it(1) {\n        Ok(_) => Ok(()),\n        Err(_) => \
             Err(Outer::State(Inner::Missing)),\n    }",
            "    x.ok_or(Outer::State(Inner::Missing))?;\n    Ok(())",
            "    x.ok_or_else(|| Outer::State(Inner::Missing))?;\n    Ok(())",
            "    let make = || Outer::State(Inner::Missing);\n    x.ok_or_else(make)?;\n    Ok(())",
            "    let make = || Outer::State(Inner::Missing);\n    if empty {\n        return \
             Err(make());\n    }\n    Ok(())",
            "    let error = Outer::State(Inner::Missing);\n    if empty {\n        return \
             Err(error);\n    }\n    Ok(())",
            "    async { Err(Outer::State(Inner::Missing)) }.await?;\n    Ok(())",
        ] {
            assert_eq!(
                checked(&loader(
                    &STATE_BULLETS,
                    &[],
                    "empty: bool, x: Option<u8>",
                    "Result<(), Outer>",
                    body
                )),
                [INNER_MISSING_DATA],
                "{body}"
            );
        }
    }

    #[test]
    fn data_is_named_by_the_outermost_constructor_and_matched_by_prefix() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Outer::S`] if s.\n",
            "/// * [`Inner::Missing`] if s.\n",
            "pub fn literal() -> Result<(), Outer> {\n",
            "    Err(Outer::S { cause: Inner::Missing })\n",
            "}\n",
            "\n",
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Wire::A`] if a.\n",
            "/// * [`Outer::State`] if b.\n",
            "/// * [`Inner::Missing`] if c.\n",
            "/// * [`Inner`] if d.\n",
            "pub fn deep() -> Result<(), Wire> {\n",
            "    Err(Wire::A(Outer::State(Inner::Missing)))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: [`Inner::Missing`] names data of [`Outer::S`], which is the head of the \
                 error that `literal` builds; remove the bullet",
                "20:1: [`Outer::State`] names data of [`Wire::A`], which is the head of the error \
                 that `deep` builds; remove the bullet",
                "21:1: [`Inner::Missing`] names data of [`Wire::A`], which is the head of the \
                 error that `deep` builds; remove the bullet",
                "22:1: [`Inner`] names data of [`Wire::A`], which is the head of the error that \
                 `deep` builds; remove the bullet",
            ]
        );
    }

    #[test]
    fn data_of_an_error_the_fn_builds_inside_another_constructor_is_reported() {
        assert_eq!(
            checked(&loader(
                &STATE_BULLETS,
                &[],
                "empty: bool",
                "Result<(), Outer>",
                "    let _w = Wrap::W(Outer::State(Inner::Missing));\n    if empty {\n        \
                 return Err(Outer::State(Inner::Missing));\n    }\n    Ok(())"
            )),
            [INNER_MISSING_DATA]
        );
    }

    #[test]
    fn data_is_read_through_the_value_positions_of_an_error() {
        for body in [
            "    Err(Outer::State(Box::new(Inner::Missing)))",
            "    Err(Outer::State(if empty { Inner::Missing } else { Inner::Other }))",
            "    Err(Outer::State(Some(Inner::Missing.clone())))",
            "    Err(Outer::State(match empty { true => &Inner::Missing, false => &Inner::Other \
             }))",
            "    Err(Outer::State({ unsafe { Inner::Missing } }))",
        ] {
            assert_eq!(
                checked(&loader(
                    &STATE_BULLETS,
                    &[],
                    "empty: bool",
                    "Result<(), Outer>",
                    body
                )),
                [INNER_MISSING_DATA],
                "{body}"
            );
        }
        assert_eq!(
            checked(&loader(
                &["[`Outer::State`], as [`Error`], if x.", STATE_BULLETS[1]],
                &[],
                "empty: bool",
                "Result<(), Error>",
                "    Err(Outer::State(Inner::Missing).into())"
            )),
            [INNER_MISSING_DATA]
        );
    }

    #[test]
    fn data_of_a_constructor_fn_or_a_respelled_error_names_the_error() {
        let source_text = concat!(
            "/// Reads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`std::io::Error`] if closed.\n",
            "/// * [`Inner::Missing`] if closed.\n",
            "pub fn read() -> std::io::Result<u8> {\n",
            "    Err(std::io::Error::other(Inner::Missing))\n",
            "}\n",
            "\n",
            "/// Evicts.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Cache`] if x.\n",
            "/// * [`InternalError::X`] if x.\n",
            "pub fn evict() -> Result<u32, Error> {\n",
            "    Err(CacheError::Internal(InternalError::X).into())\n",
            "}\n",
            "\n",
            "/// Errors.\n",
            "pub enum Error {\n",
            "    /// Cache.\n",
            "    Cache(#[from] CacheError),\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `read` returns the error that `std::io::Error::other` builds, but its \
                 bullet has no `returned from` clause; write \"* [`std::io::Error`] returned from \
                 [`std::io::Error::other`] if ...\"",
                "8:1: [`Inner::Missing`] names data of [`std::io::Error`], which is the head of \
                 the error that `read` builds; remove the bullet",
                "20:1: [`InternalError::X`] names data of [`Error::Cache`], which is the head of \
                 the error that `evict` builds; remove the bullet",
            ]
        );
    }

    #[test]
    fn a_path_written_where_it_may_be_an_error_keeps_its_head() {
        for body in [
            "    stash(Inner::Missing);\n    if empty {\n        return \
             Err(Outer::State(Inner::Missing));\n    }\n    Ok(())",
            "    Err(Outer::State(pick(Inner::Missing)))",
            "    let cause = if empty { Inner::Missing } else { Inner::Other };\n    \
             Err(Outer::State(cause))",
            "    Err(Outer::State(xs.iter().map(|_| Inner::Missing).count()))",
            "    Err(Outer::State(Inner::Missing + 1))",
        ] {
            assert_eq!(
                checked(&loader(
                    &STATE_BULLETS,
                    &[],
                    "empty: bool, xs: &[u8]",
                    "Result<(), Outer>",
                    body
                )),
                Vec::<String>::new(),
                "{body}"
            );
        }
    }

    #[test]
    fn an_error_built_in_the_arguments_by_its_own_route_keeps_its_head() {
        let bullets = ["[`Outer::N`] if n.", "[`Outer::Plain`] if missing."];
        for (body, calls) in [
            ("    Err(Outer::N(x.ok_or(Outer::Plain)?))", &[][..]),
            (
                "    Err(Outer::N(match x { Some(v) => v, None => return Err(Outer::Plain) }))",
                &[],
            ),
            (
                "    Err(Outer::N(items.iter().map(|_| \
                 Err(Outer::Plain)).collect::<Result<Vec<u8>, Outer>>()?[0]))",
                &[],
            ),
            ("    Err(Outer::N({ my_bail!(Outer::Plain); 1 }))", &[]),
            (
                "    Err(Outer::N(pick(Outer::Plain)?))",
                &["[`pick`]'s errors."],
            ),
        ] {
            assert_eq!(
                checked(&loader(
                    &bullets,
                    calls,
                    "x: Option<u8>, items: &[u8]",
                    "Result<(), Outer>",
                    body
                )),
                Vec::<String>::new(),
                "{body}"
            );
        }
    }

    #[test]
    fn data_of_a_constructor_that_is_no_error_of_the_fn_keeps_its_head() {
        for (bullet, body, calls) in [
            (
                "[`Inner::Missing`] if c.",
                "    stash(Outer::State(Inner::Missing));\n    Ok(n)",
                &[][..],
            ),
            (
                "[`Inner::Missing`] if c.",
                "    let _p = Poll::Ready(Err::<(), Inner>(Inner::Missing));\n    Ok(n)",
                &[],
            ),
            (
                "[`Inner::Missing`] if c.",
                "    let _t = spawn(async move { Err::<(), Outer>(Outer::State(Inner::Missing)) \
                 });\n    Ok(n)",
                &[],
            ),
            (
                "[`Outer::Closed`] if c.",
                "    let mut result = Ok(n);\n    if n == 0 {\n        result = \
                 Err(Outer::Closed);\n    }\n    result",
                &[],
            ),
            (
                "[`Outer::Closed`] if c.",
                "    let result = loop {\n        if n == 0 {\n            break \
                 Err(Outer::Closed);\n        }\n        break Ok(n);\n    };\n    result",
                &[],
            ),
            (
                "[`Outer::Closed`] if c.",
                "    let flow = ControlFlow::Break(Outer::Closed);\n    finish(flow, n)",
                &["[`finish`]'s errors."],
            ),
            (
                "[`Outer::Closed`] if c.",
                "    items.iter().map(|_| Err(Outer::Closed)).collect::<Result<Vec<u8>, \
                 Outer>>()?;\n    Ok(n)",
                &[],
            ),
            (
                "[`Outer::Closed`] if c.",
                "    my_bail!(Outer::Closed);\n    Ok(n)",
                &[],
            ),
        ] {
            assert_eq!(
                checked(&loader(
                    &[bullet],
                    calls,
                    "n: u8, items: &[u8]",
                    "Result<u8, Outer>",
                    body
                )),
                Vec::<String>::new(),
                "{body}"
            );
        }
    }

    #[test]
    fn unmentioned_and_inner_first_heads_keep_their_findings() {
        assert_eq!(
            checked(&loader(
                &[STATE_BULLETS[0], "[`Inner::Other`] if something else."],
                &[],
                "empty: bool",
                "Result<(), Outer>",
                "    if empty {\n        return Err(Outer::State(Inner::Missing));\n    }\n    \
                 Ok(())"
            )),
            [
                "8:1: [`Inner::Other`] is documented under `Returned directly`, but `load` never \
                 returns it directly; remove the bullet, or document the call that returns it \
                 under `Forwarded from calls`",
            ]
        );
        assert_eq!(
            checked(&loader(
                &["[`Inner::X`], as [`Outer::V`], if x."],
                &[],
                "",
                "Result<u32, Outer>",
                "    Err(Outer::V(Inner::X))"
            )),
            [
                "7:1: `load` returns [`Outer::V`] directly without converting it, but its bullet \
                 names [`Inner::X`] and says \", as [`Outer::V`]\"; name the error by its \
                 outermost constructor, as \"* [`Outer::V`] if ...\"",
            ]
        );
    }

    #[test]
    fn data_names_the_outermost_built_error_of_its_first_mention() {
        let bullets = [
            "[`Outer::V`] if v.",
            "[`Outer::W`] if w.",
            "[`Inner::X`] if x.",
        ];
        for (body, error) in [
            (
                "    if c {\n        return Err(Outer::V(Inner::X));\n    }\n    \
                 Err(Outer::W(Inner::X))",
                "Outer::V",
            ),
            (
                "    if c {\n        return Err(Outer::W(Inner::X));\n    }\n    \
                 Err(Outer::V(Inner::X))",
                "Outer::W",
            ),
            (
                "    if c {\n        return Err(Outer::V(Outer::W(Inner::X)));\n    }\n    \
                 Err(Outer::W(Inner::Y))",
                "Outer::V",
            ),
        ] {
            assert_eq!(
                checked(&loader(&bullets, &[], "c: bool", "Result<(), Outer>", body)),
                [format!(
                    "9:1: [`Inner::X`] names data of [`{error}`], which is the head of the error \
                     that `load` builds; remove the bullet"
                )],
                "{body}"
            );
        }
    }

    /// # Returns
    ///
    /// The finding of a duplicate call bullet `quoted` at `line`, which is for `first`, and, if
    /// `suggestion` is set, asks for it as the callee's one bullet.
    fn duplicate(line: usize, quoted: &str, first: &str, suggestion: Option<&str>) -> String {
        let advice = suggestion.map_or_default(|suggestion| {
            format!(", and document its errors with \"{suggestion}\"")
        });
        format!(
            "{line}:1: \"{quoted}\" is another bullet for {first}, which takes one bullet; remove \
             it{advice}"
        )
    }

    /// # Returns
    ///
    /// The finding of the bullet `quoted` at `line` of the `anyhow` fn `fn_name`, which suggests
    /// `suggestion`.
    fn anyhow_as(line: usize, fn_name: &str, quoted: &str, suggestion: &str) -> String {
        format!(
            "{line}:1: `{fn_name}` is an `anyhow` fn, whose bullets take no `as` clause, but \
             \"{quoted}\" has one; write \"{suggestion}\""
        )
    }

    /// # Returns
    ///
    /// [`subject`] with `anyhow::Result<()>` as its return type.
    fn anyhow_subject(direct: &[&str], calls: &[&str], body: &str) -> String {
        subject(direct, calls, body).replace("Result<(), Error>", "anyhow::Result<()>")
    }

    #[test]
    fn second_bullets_for_a_callee_are_reported_whatever_their_as_clause() {
        let body = "    load()?;\n    Ok(())";
        let plain = "[`load`]'s errors.";
        let suggestion = Some("* [`load`]'s errors.");
        for second in [plain, "[`load`]'s errors, as [`Error::V`]."] {
            assert_eq!(
                checked(&subject(&[], &[plain, second], body)),
                [duplicate(
                    8,
                    second.trim_end_matches('.'),
                    "[`load`]",
                    suggestion
                )],
                "`{second}`"
            );
        }
        assert_eq!(
            checked(&subject(
                &[],
                &[plain, "[`load`]'s errors, as [`Error::V`] and also."],
                body
            )),
            [
                "8:1: write \"* [`load`]'s errors.\", followed by \", as [`E::V`]\" if the errors \
                 are mapped explicitly"
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[plain, "[`crate::load`]'s errors.", "[`::load`]'s errors."],
                body
            )),
            [
                duplicate(8, "[`load`]'s errors", "[`load`]", suggestion),
                duplicate(9, "[`load`]'s errors", "[`load`]", suggestion),
            ]
        );
        let mapped = "    load().map_err(Error::V)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`load`]'s errors, as [`Error::V`].",
                    "[`load`]'s errors, as [`Error::V`]."
                ],
                mapped
            )),
            [duplicate(
                8,
                "[`load`]'s errors, as [`Error::V`]",
                "[`load`]",
                Some("* [`load`]'s errors, as [`Error::V`].")
            )]
        );
        let unresolved = "    load().map_err(to_status)?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`load`]'s errors, as [`A`].",
                    "[`load`]'s errors, as [`B`]."
                ],
                unresolved
            )),
            [format!(
                "{}, naming what the errors become in place of `[..]`",
                duplicate(
                    8,
                    "[`load`]'s errors, as [`B`]",
                    "[`load`]",
                    Some("* [`load`]'s errors, as [..].")
                )
            )]
        );
    }

    #[test]
    fn bullets_for_one_callee_through_a_use_item_are_duplicates() {
        let source_text = |calls: &[&str]| {
            format!(
                "use store::load;\n{}",
                subject(
                    &[],
                    calls,
                    "    load()?;\n    store::load().map_err(Error::Db)?;\n    Ok(())"
                )
            )
        };
        assert_eq!(
            checked(&source_text(&[
                "[`load`]'s errors.",
                "[`store::load`]'s errors, as [`Error::Db`]."
            ])),
            [duplicate(
                9,
                "[`store::load`]'s errors, as [`Error::Db`]",
                "[`load`]",
                Some("* [`load`]'s errors.")
            )]
        );
        assert_eq!(
            checked(&source_text(&["[`load`]'s errors."])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[])),
            [
                "6:11: `subject` forwards errors from `load` in more than one way (unmapped and \
                 mapped into [`Error::Db`]), but `Forwarded from calls` has no bullet for it; add \
                 \"* [`load`]'s errors.\""
            ]
        );
    }

    #[test]
    fn parameter_and_macro_callees_take_one_bullet() {
        let source_text = |calls: &[&str]| {
            format!(
                "/// Calls back.\n///\n{}fn subject(callback: impl Fn() -> Result<(), E>, out: \
                 &mut String) -> Result<(), Error> {{\n    callback()?;\n    \
                 callback().map_err(Error::Io)?;\n    write!(out, \"a\")?;\n    write!(out, \
                 \"b\").map_err(Error::Io)\n}}\n",
                errors_doc("", &[], calls)
            )
        };
        assert_eq!(
            checked(&source_text(&[
                "`callback`'s errors.",
                "[`write!`]'s errors.",
                "`callback`'s errors, as [`Error::Io`].",
                "[`write!`]'s errors, as [`Error::Io`]."
            ])),
            [
                duplicate(
                    9,
                    "`callback`'s errors, as [`Error::Io`]",
                    "`callback`",
                    Some("* `callback`'s errors.")
                ),
                duplicate(
                    10,
                    "[`write!`]'s errors, as [`Error::Io`]",
                    "[`write!`]",
                    Some("* [`write!`]'s errors.")
                ),
            ]
        );
        assert_eq!(
            checked(&source_text(&[
                "`callback`'s errors.",
                "[`write!`]'s errors."
            ])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[
                "`callback`'s errors.",
                "[`callback`]'s errors.",
                "[`write!`]'s errors."
            ])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn calls_that_share_a_bullet_are_one_callee() {
        let source_text = |bullet: &str| {
            format!(
                "impl Client {{\n    /// Loads.\n    ///\n{}    fn subject(&self) -> Result<(), \
                 Error> {{\n        self.load()?;\n        \
                 self.inner.load().map_err(Error::V)?;\n        Ok(())\n    }}\n}}\n",
                errors_doc("    ", &[], &[bullet])
            )
        };
        assert_eq!(
            checked(&source_text("[`Inner::load`]'s errors.")),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text("[`Inner::load`]'s errors, as [`Error::V`].")),
            [
                "8:5: `subject` forwards errors from `Inner::load` in more than one way (unmapped \
                 and mapped into [`Error::V`]), which takes no `as` clause, but its bullet says \
                 \", as [`Error::V`]\"; write \"* [`Inner::load`]'s errors.\""
            ]
        );
    }

    #[test]
    fn a_duplicate_of_a_stale_bullet_is_reported_as_a_duplicate_only() {
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`load`]'s errors.",
                    "[`load`]'s errors.",
                    "[`gone`]'s errors.",
                    "[`gone`]'s errors, as [`Error::Gone`]."
                ],
                "    load()"
            )),
            [
                duplicate(
                    8,
                    "[`load`]'s errors",
                    "[`load`]",
                    Some("* [`load`]'s errors.")
                ),
                "9:1: \"[`gone`]'s errors\" names a function whose errors `subject` never forwards"
                    .to_owned(),
                duplicate(
                    10,
                    "[`gone`]'s errors, as [`Error::Gone`]",
                    "[`gone`]",
                    None
                ),
            ]
        );
    }

    #[test]
    fn mixed_callees_name_each_way_their_errors_leave() {
        for (body, ways) in [
            (
                "    load()?;\n    load().map_err(Error::A)?;\n    Ok(())",
                "unmapped and mapped into [`Error::A`]",
            ),
            (
                "    load().map_err(|e| if e.a() { Error::A } else { Error::B })?;\n    \
                 load().map_err(Error::C)?;\n    Ok(())",
                "mapped into [`Error::A`], mapped into [`Error::B`] and mapped into [`Error::C`]",
            ),
            (
                "    load()?;\n    load().map_err(Into::into)?;\n    Ok(())",
                "unmapped and converted into [`Error`]",
            ),
            (
                "    load()?;\n    load().context(\"c\")?;\n    Ok(())",
                "unmapped and wrapped in an [`anyhow::Error`]",
            ),
            (
                "    load().map_err(to_status)?;\n    load()?;\n    load()?;\n    Ok(())",
                "mapped with `to_status` and unmapped",
            ),
        ] {
            assert_eq!(
                checked(&subject(
                    &[],
                    &["[`load`]'s errors, as [`Error::A`]."],
                    body
                )),
                [format!(
                    "7:1: `subject` forwards errors from `load` in more than one way ({ways}), \
                     which takes no `as` clause, but its bullet says \", as [`Error::A`]\"; write \
                     \"* [`load`]'s errors.\""
                )],
                "`{body}`"
            );
            assert_eq!(
                checked(&subject(&[], &["[`load`]'s errors."], body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
        let unknown_own_type = "/// Does.\n///\n/// # Errors\n///\n/// ## Forwarded from \
                                calls\n///\n/// * [`load`]'s errors, as [`DbError`].\nfn \
                                subject() -> DbResult<()> {\n    load()?;\n    \
                                load().map_err(Into::into)?;\n    Ok(())\n}\n";
        assert_eq!(
            checked(unknown_own_type),
            [
                "7:1: `subject` forwards errors from `load` in more than one way (unmapped and \
                 converted into an error type that `errors-doc` can't name), which takes no `as` \
                 clause, but its bullet says \", as [`DbError`]\"; write \"* [`load`]'s errors.\""
            ]
        );
    }

    #[test]
    fn free_text_after_a_mixed_callees_bullet_is_unchecked() {
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`load`]'s errors, when the file or the DB fails, as [`Error::Io`] or \
                     [`Error::Db`]."
                ],
                "    load().map_err(Error::Io)?;\n    load().map_err(Error::Db)"
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_mixed_callee_is_reported_missing_once() {
        assert_eq!(
            checked(&subject(
                &[],
                &["[`other`]'s errors."],
                "    other()?;\n    load().map_err(Error::Io)?;\n    \
                 load().map_err(Error::Db)?;\n    load()"
            )),
            [
                "10:30: `subject` forwards errors from `load` in more than one way (mapped into \
                 [`Error::Io`], mapped into [`Error::Db`] and unmapped), but `Forwarded from \
                 calls` has no bullet for it; add \"* [`load`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[],
                "    self.a.load()?;\n    self.b.load().map_err(Error::V)?;\n    Ok(())"
            )),
            [
                "5:18: `subject` forwards errors from `load` in more than one way (unmapped and \
                 mapped into [`Error::V`]), but `Forwarded from calls` has no bullet for it; add \
                 \"* [`<type>::load`]'s errors.\", with the method's type or trait in place of \
                 `<type>`"
            ]
        );
    }

    #[test]
    fn one_mapping_of_a_callee_keeps_its_as_clause() {
        let body = "    load().map_err(Error::Io)?;\n    load().map_err(|e| Error::Io(e))?;\n    \
                    parse().map_err(|e| if e.is_range() { Error::Range } else { Error::Syntax \
                    })?;\n    parse().map_err(|e| if e.is_syntax() { Error::Syntax } else { \
                    Error::Range })";
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`parse`]'s errors.",
                    "[`load`]'s errors, as [`Error::Io`]."
                ],
                body
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`]'s errors.", "[`parse`]'s errors."],
                body
            )),
            [
                "7:1: `subject` maps errors from `load` into [`Error::Io`], but its bullet has no \
                 `as` clause; write \"* [`load`]'s errors, as [`Error::Io`].\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`load`]'s errors, as [`Error::Io`].",
                    "[`parse`]'s errors, as [`Error::Syntax`] or [`Error::Range`]."
                ],
                body
            )),
            [
                "8:1: `subject` forwards errors from `parse` in more than one way (mapped into \
                 [`Error::Range`] and mapped into [`Error::Syntax`]), which takes no `as` clause, \
                 but its bullet says \", as [`Error::Syntax`] or [`Error::Range`]\"; write \"* \
                 [`parse`]'s errors.\""
            ]
        );
    }

    #[test]
    fn heads_for_a_mixed_callee_suggest_its_one_bullet() {
        let body = "    load()?;\n    load().map_err(Error::Io)";
        assert_eq!(
            checked(&subject(
                &["[`Error::Io`] if the file can't be read."],
                &[],
                body
            )),
            [
                "7:1: [`Error::Io`] is what `subject` maps `load`'s errors into; replace the \
                 bullet with \"* [`load`]'s errors.\" under `Forwarded from calls`",
                "9:11: `subject` forwards errors from `load` in more than one way (unmapped and \
                 mapped into [`Error::Io`]), but `Forwarded from calls` has no bullet for it; add \
                 \"* [`load`]'s errors.\"",
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`load`] if the file can't be read."],
                &[],
                body
            )),
            [
                "7:1: [`load`] names a function whose errors `subject` forwards rather than an \
                 error; replace the bullet with \"* [`load`]'s errors.\" under `Forwarded from \
                 calls`"
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`Error::Io`] if the file can't be read."],
                &["[`load`]'s errors."],
                body
            )),
            [
                "7:1: [`Error::Io`] is what `subject` maps `load`'s errors into, which \"* \
                 [`load`]'s errors.\" documents under `Forwarded from calls`; remove the bullet"
            ]
        );
    }

    #[test]
    fn differently_qualified_method_bullets_are_separate_callees() {
        let body = "    store.insert(1)?;\n    cache.insert(1).map_err(Error::Cache)";
        let calls = [
            "[`Store::insert`]'s errors.",
            "[`Cache::insert`]'s errors, as [`Error::Cache`].",
        ];
        assert_eq!(checked(&subject(&[], &calls, body)), Vec::<String>::new());
        assert_eq!(
            checked(&subject(
                &[],
                &[
                    "[`Store::insert`]'s errors, as [`Error::Store`].",
                    "[`Cache::insert`]'s errors, as [`Error::Cache`]."
                ],
                "    store.insert(1).map_err(Error::Store)?;\n    \
                 cache.insert(1).map_err(Error::Cache)"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&anyhow_subject(&[], &calls, body)),
            [anyhow_as(
                8,
                "subject",
                "[`Cache::insert`]'s errors, as [`Error::Cache`]",
                "* [`Cache::insert`]'s errors."
            )]
        );
    }

    #[test]
    fn nested_calls_share_their_callees_bullet() {
        assert_eq!(
            checked(
                &subject(
                    &[],
                    &[
                        "[`load`]'s errors.",
                        "[`retry`]'s errors, as [`Error::Retry`]."
                    ],
                    "    load()?;\n    retry(|| async { load() }).await.map_err(Error::Retry)"
                )
                .replace("fn subject", "async fn subject")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(
                &subject(
                    &["[`tokio::task::JoinError`], as [`Error::Join`], if the task fails."],
                    &["[`run`]'s errors."],
                    "    tokio::spawn(async move {\n        run()?;\n        \
                     run().map_err(Error::Io)\n    })\n    .await\n    .map_err(Error::Join)?"
                )
                .replace("fn subject", "async fn subject")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`]'s errors."],
                "    let fetch = || load();\n    fetch()?;\n    load().map_err(Error::V)?;\n    \
                 Ok(())"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(
                &subject(
                    &[],
                    &["[`load`]'s errors."],
                    "    Box::pin(async move {\n        load()?;\n        \
                     load().map_err(Error::V)?;\n        Ok(())\n    })"
                )
                .replace(
                    "Result<(), Error>",
                    "Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>"
                )
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn anyhow_fns_take_no_as_clause_for_any_conversion() {
        let source_text = |direct: &str, calls: &[&str]| {
            format!(
                "use anyhow::Context;\n{}",
                anyhow_subject(
                    &["[`Error::Bad`] if `x` is 0.", direct],
                    calls,
                    "    a().map_err(anyhow::Error::from)?;\n    b().map_err(From::from)?;\n    \
                     c().context(\"c\")?;\n    match d() {\n        Ok(()) => {}\n        Err(e) \
                     => return Err(e.into()),\n    }\n    e().map_err(|e| \
                     anyhow::anyhow!(e))?;\n    f().map_err(other::to_status)?;\n    \
                     g().map_err(Error::Io)?;\n    if x == 0 {\n        return \
                     Err(Error::Bad.into());\n    }\n    if x == 1 {\n        return \
                     Err(anyhow::Error::from(Error::Worse));\n    }\n    anyhow::bail!(\"bad\")",
                )
                .replace("fn subject()", "fn subject(x: u8)")
                .replace(
                    "Returned directly\n///\n",
                    "Returned directly\n///\n/// * [`anyhow::Error`] otherwise.\n",
                )
            )
        };
        let calls = ["a", "b", "c", "d", "e", "f", "g"].map(|name| format!("[`{name}`]'s errors."));
        let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
        assert_eq!(
            checked(&source_text("[`Error::Worse`] if `x` is 1.", &calls)),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&anyhow_subject(
                &[],
                &[],
                "    g().map_err(Error::Io)?;\n    f().map_err(to_status)?;\n    Ok(())"
            )),
            [
                "5:27: `subject` maps errors from `g` into [`Error::Io`], but `Forwarded from \
                 calls` has no bullet for it; add \"* [`g`]'s errors.\"",
                "6:27: `subject` maps errors from `f` with `to_status`, which `errors-doc` can't \
                 resolve, but `Forwarded from calls` has no bullet for it; add \"* [`f`]'s \
                 errors.\"",
            ]
        );
        let mut with_as: Vec<String> = calls
            .iter()
            .map(|bullet| bullet.replace('.', ", as [`anyhow::Error`]."))
            .collect();
        with_as[6] = "[`g`]'s errors, as [`Error::Io`].".to_owned();
        let with_as: Vec<&str> = with_as.iter().map(String::as_str).collect();
        let findings = checked(&source_text(
            "[`Error::Worse`], as [`anyhow::Error`], if `x` is 1.",
            &with_as,
        ));
        let mut expected = vec![anyhow_as(
            10,
            "subject",
            "[`Error::Worse`], as [`anyhow::Error`]",
            "* [`Error::Worse`] if ...",
        )];
        for (offset, name) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
            expected.push(format!(
                "{}:1: `subject` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`{name}`]'s errors, as [`anyhow::Error`]\" has one; write \"* [`{name}`]'s \
                 errors.\"",
                14 + offset
            ));
        }
        expected.push(
            "20:1: `subject` is an `anyhow` fn, whose bullets take no `as` clause, but \"[`g`]'s \
             errors, as [`Error::Io`]\" has one; write \"* [`g`]'s errors.\""
                .to_owned(),
        );
        assert_eq!(findings, expected);
    }

    #[test]
    fn anyhow_heads_of_mapped_join_errors_factories_and_helpers_take_no_as_clause() {
        let joined = |direct: &str| {
            checked(
                &anyhow_subject(
                    &[direct],
                    &[],
                    "    tokio::spawn(async {}).await.map_err(Error::Join)?;\n    Ok(())",
                )
                .replace("fn subject", "async fn subject"),
            )
        };
        assert_eq!(
            joined("[`tokio::task::JoinError`] if the task panics."),
            Vec::<String>::new()
        );
        assert_eq!(
            joined("[`tokio::task::JoinError`], as [`Error::Join`], if the task panics."),
            [anyhow_as(
                7,
                "subject",
                "[`tokio::task::JoinError`], as [`Error::Join`]",
                "* [`tokio::task::JoinError`] if ..."
            )]
        );
        let factory = |direct: &str| {
            checked(&anyhow_subject(
                &[direct],
                &[],
                "    let too_large = || Error::TooLarge;\n    if big() {\n        return \
                 Err(too_large().into());\n    }\n    Ok(())",
            ))
        };
        assert_eq!(
            factory("[`Error::TooLarge`] if the size is too large."),
            Vec::<String>::new()
        );
        assert_eq!(
            factory("[`Error::TooLarge`], as [`anyhow::Error`], if the size is too large."),
            [anyhow_as(
                7,
                "subject",
                "[`Error::TooLarge`], as [`anyhow::Error`]",
                "* [`Error::TooLarge`] if ..."
            )]
        );
        let helper = |direct: &str| {
            checked(&format!(
                    "fn transport_error(message: &str) -> Error {{\n    build(message)\n}}\n{}",
                    anyhow_subject(
                        &[direct],
                        &[],
                        "    if closed() {\n        return \
                         Err(transport_error(\"closed\").into());\n    }\n    Ok(())"
                    )
                ))
        };
        assert_eq!(
            helper("[`anyhow::Error`] if the channel is closed."),
            Vec::<String>::new()
        );
        assert_eq!(
            helper("[`anyhow::Error`], as [`Error`], if the channel is closed."),
            [anyhow_as(
                10,
                "subject",
                "[`anyhow::Error`], as [`Error`]",
                "* [`anyhow::Error`] if ..."
            )]
        );
    }

    #[test]
    fn anyhow_as_clauses_with_another_finding_get_only_that_one() {
        assert_eq!(
            checked(&anyhow_subject(
                &[],
                &[
                    "[`load`]'s errors.",
                    "[`gone`]'s errors, as [`anyhow::Error`]."
                ],
                "    load()?;\n    Ok(())"
            )),
            ["8:1: \"[`gone`]'s errors\" names a function whose errors `subject` never forwards"]
        );
        assert_eq!(
            checked(&anyhow_subject(
                &[],
                &[
                    "[`load`]'s errors.",
                    "[`load`]'s errors, as [`anyhow::Error`]."
                ],
                "    load()?;\n    load().map_err(Into::into)"
            )),
            [duplicate(
                8,
                "[`load`]'s errors, as [`anyhow::Error`]",
                "[`load`]",
                Some("* [`load`]'s errors.")
            )]
        );
        assert_eq!(
            checked(&anyhow_subject(
                &["[`Inner::X`], as [`Outer::V`], if x."],
                &[],
                "    Err(Outer::V(Inner::X).into())"
            )),
            [
                "7:1: `subject` returns [`Outer::V`] directly, but its bullet names [`Inner::X`] \
                 and says \", as [`Outer::V`]\"; name the error by its outermost constructor, as \
                 \"* [`Outer::V`] if ...\""
            ]
        );
        assert_eq!(
            checked(&anyhow_subject(
                &[
                    "[`Outer::V`] if x.",
                    "[`Inner::X`], as [`anyhow::Error`], if x."
                ],
                &[],
                "    Err(Outer::V(Inner::X).into())"
            )),
            [
                "8:1: [`Inner::X`] names data of [`Outer::V`], which is the head of the error \
                 that `subject` builds; remove the bullet"
            ]
        );
        assert_eq!(
            checked(&anyhow_subject(
                &["[`Error::A`], as [`anyhow::Error`], if a."],
                &[],
                "    Ok(())"
            )),
            [
                "7:1: [`Error::A`] is documented under `Returned directly`, but `subject` never \
                 returns it directly; remove the bullet, or document the call that returns it \
                 under `Forwarded from calls`"
            ]
        );
    }

    #[test]
    fn anyhow_trait_method_declarations_take_no_as_clause() {
        let declaration = |signature: &str| {
            checked(&format!(
                "/// A sink.\npub trait Sink {{\n{}    fn submit(&self) -> {signature};\n}}\n",
                errors_doc(
                    "    ",
                    &["[`Error::Full`], as [`anyhow::Error`], if the sink is full."],
                    &[]
                )
                .replace(
                    "    /// # Errors",
                    "    /// Submits.\n    ///\n    /// # Errors"
                )
            ))
        };
        assert_eq!(
            declaration("anyhow::Result<()>"),
            [
                "9:5: `submit` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`Error::Full`], as [`anyhow::Error`]\" has one; write \"* [`Error::Full`] if \
                 ...\""
            ]
        );
        assert_eq!(declaration("Result<(), Error>"), Vec::<String>::new());
    }

    #[test]
    fn anyhow_fns_are_recognized_by_their_return_type() {
        let source_text = |prefix: &str, signature: &str| {
            format!(
                "{prefix}{}",
                subject(
                    &[],
                    &["[`load`]'s errors, as [`Error::V`]."],
                    "    load().map_err(Error::V)?;\n    Ok(())"
                )
                .replace("Result<(), Error>", signature)
            )
        };
        assert_eq!(
            checked(&source_text("use anyhow::Result;\n", "Result<()>")),
            [
                "8:1: `subject` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`load`]'s errors, as [`Error::V`]\" has one; write \"* [`load`]'s errors.\""
            ]
        );
        assert_eq!(
            checked(&source_text("", "Result<(), anyhow::Error>")),
            [anyhow_as(
                7,
                "subject",
                "[`load`]'s errors, as [`Error::V`]",
                "* [`load`]'s errors."
            )]
        );
        for (prefix, signature) in [
            ("type Result<T> = anyhow::Result<T>;\n", "Result<()>"),
            ("use anyhow::Error;\n", "Result<(), Error>"),
        ] {
            assert_eq!(
                checked(&source_text(prefix, signature)),
                Vec::<String>::new(),
                "`{prefix}`"
            );
        }
    }

    #[test]
    fn closure_value_of_a_variant_call_needs_no_bullet_or_annotation() {
        let source_text = concat!(
            "pub enum Error { NotFound(u64) }\n",
            "\n",
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::NotFound`] if the job is missing.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "pub fn run(id: u64) -> Result<(), Error> {\n",
            "    wait(|| Error::NotFound(id))\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
        let without_returned_directly = source_text.replace(
            "/// ## Returned directly\n///\n/// * [`Error::NotFound`] if the job is \
             missing.\n///\n",
            "",
        );
        assert_eq!(checked(&without_returned_directly), Vec::<String>::new());
    }

    #[test]
    fn constructor_closure_values_build_values_and_constructor_fns_stay_calls() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "pub fn ctor(id: u64) -> Result<(), Error> {\n",
            "    wait(|| Error::not_found(id))?;\n",
            "    wait(|| Wrapper(id))?;\n",
            "    wait(|| Self::NotFound(id))?;\n",
            "    wait(|| NotFound(id))?;\n",
            "    wait(|| Error::Bad { id })?;\n",
            "    wait(|| { return Error::NotFound(id); })\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:34: can't tell whether `Error::not_found` can fail: add \"* \
                 [`Error::not_found`]'s errors.\" if it can, or declare the closure's return \
                 type, as in `|..| -> T { .. }`, if it can't",
            ]
        );
    }

    #[test]
    fn constructor_closure_values_of_async_blocks_let_closures_and_mapped_calls_build_values() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "pub fn by_async(id: u64) -> Result<(), Error> {\n",
            "    wait(|| async move { Ctx::Job(id) })\n",
            "}\n",
            "\n",
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "pub fn by_name(id: u64, ids: &[u64]) -> Result<(), Error> {\n",
            "    let _count = ids.iter().map(|other| Error::NotFound(*other)).count();\n",
            "    let make = || Error::NotFound(id);\n",
            "    wait(make)\n",
            "}\n",
            "\n",
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors, as [`Error::Wrap`].\n",
            "pub fn mapped(id: u64) -> Result<(), Error> {\n",
            "    wait(|| Ctx::Job(id)).map_err(Error::Wrap)?;\n",
            "    wait(|| if id > 1 { Ctx::Job(id) } else { return Ctx::Idle; \
             }).map_err(Error::Wrap)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn constructors_at_the_fns_own_sites_and_err_closure_values_keep_their_obligations() {
        let source_text = concat!(
            "/// Loads the step.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "pub fn load(id: u64) -> Result<(), Error> {\n",
            "    wait(|| Step::Load(id))?;\n",
            "    Step::Load(id)?;\n",
            "    wait(|| Err(Error::NotFound(id)))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:19: `load` forwards errors from `Step::Load`, but `Forwarded from calls` has \
                 no bullet for it; add \"* [`Step::Load`]'s errors.\"",
                "11:13: `load` returns [`Error::NotFound`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Error::NotFound`] if ...\"",
            ]
        );
    }

    #[test]
    fn forward_bullet_for_a_variant_closure_value_is_still_a_format_finding() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "/// * [`Error::NotFound`]'s errors.\n",
            "pub fn run(id: u64) -> Result<(), Error> {\n",
            "    wait(|| Error::NotFound(id))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: \"[`Error::NotFound`]'s errors\" names a type, not a function; name the \
                 function whose errors are forwarded, or write \"* [`Error::NotFound`] if ...\" \
                 under `## Returned directly` for an error the fn returns",
            ]
        );
    }

    #[test]
    fn catch_all_arm_mapped_under_a_question_mark_forwards_the_matched_call() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors, as [`Failure::Local`].\n",
            "fn e() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),\n",
            "        result => result.map_err(Failure::Local)?,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn returned_directly_bullet_for_a_catch_all_arms_target_is_replaced_by_the_calls_bullet() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Failure::Local`] if the write fails.\n",
            "fn e() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),\n",
            "        result => result.map_err(Failure::Local)?,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Failure::Local`] is what `e` maps `write`'s errors into; replace the \
                 bullet with \"* [`write`]'s errors, as [`Failure::Local`].\" under `Forwarded \
                 from calls`",
            ]
        );
    }

    #[test]
    fn missing_as_clause_of_a_catch_all_arms_mapping_is_asked_for_at_the_bullet() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors.\n",
            "fn e() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}\n",
            "        result => result.map_err(Failure::Local)?,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `e` maps errors from `write` into [`Failure::Local`], but its bullet has no \
                 `as` clause; write \"* [`write`]'s errors, as [`Failure::Local`].\"",
            ]
        );
    }

    #[test]
    fn every_use_of_a_whole_value_arm_binding_forwards_the_matched_call() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors, as [`Failure::Local`].\n",
            "fn block_arm(retries: u8) -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.is_pipe() => {}\n",
            "        result => {\n",
            "            result.map_err(Failure::Local)?;\n",
            "        }\n",
            "    }\n",
            "    match write() {\n",
            "        Ok(()) => {}\n",
            "        mut result if retries == 0 => {\n",
            "            let last = result;\n",
            "            last.map_err(Failure::Local)?;\n",
            "        }\n",
            "        _ => {}\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors, as [`Failure::Local`].\n",
            "fn at_err() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Ok(()) => {}\n",
            "        result @ Err(_) => return result.map_err(Failure::Local),\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors.\n",
            "fn bare() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.is_pipe() => {}\n",
            "        result => { result?; }\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors.\n",
            "fn returned() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.is_pipe() => {}\n",
            "        result => return result,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors.\n",
            "async fn ctx() -> anyhow::Result<()> {\n",
            "    match write().await {\n",
            "        Err(error) if error.is_pipe() => {}\n",
            "        result => {\n",
            "            result.context(\"writing\")?;\n",
            "        }\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn plain_question_mark_catch_all_arm_reports_once_at_the_call() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`other`]'s errors.\n",
            "fn single() -> Result<(), Failure> {\n",
            "    other()?;\n",
            "    match write() {\n",
            "        Err(error) if error.is_pipe() => {}\n",
            "        result => result?,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:11: `single` forwards errors from `write`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`write`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn plain_question_mark_catch_all_arm_after_an_arm_catching_every_error_still_forwards() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors.\n",
            "fn e() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(_) => {}\n",
            "        result => result?,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn catch_all_arm_after_an_arm_catching_every_error_binds_no_call() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors, as [`Failure::Local`].\n",
            "fn caught() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(_) => {}\n",
            "        result => {\n",
            "            result.map_err(Failure::Local)?;\n",
            "        }\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`write`]'s errors\" names a function whose errors `caught` never forwards",
                "12:43: `caught` returns [`Failure::Local`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Failure::Local`] if ...\"",
            ]
        );
    }

    #[test]
    fn arm_binding_of_an_ok_only_subpattern_binds_no_call() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors, as [`Failure::Local`].\n",
            "fn ok_only() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        result @ Ok(_) => {\n",
            "            result.map_err(Failure::Local)?;\n",
            "        }\n",
            "        Err(_) => {}\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`write`]'s errors\" names a function whose errors `ok_only` never \
                 forwards",
                "11:43: `ok_only` returns [`Failure::Local`] directly, but `Returned directly` \
                 has no bullet for it; add \"* [`Failure::Local`] if ...\"",
            ]
        );
    }

    #[test]
    fn catch_all_arm_on_a_callee_that_cant_be_named_binds_no_call() {
        let source_text = concat!(
            "impl S {\n",
            "    /// Runs.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Returned directly\n",
            "    ///\n",
            "    /// * [`Failure::Local`] if the write fails.\n",
            "    fn unnamed(&self) -> Result<(), Failure> {\n",
            "        match (self.f)() {\n",
            "            Err(error) if error.is_pipe() => {}\n",
            "            result => {\n",
            "                result.map_err(Failure::Local)?;\n",
            "            }\n",
            "        }\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn arm_binding_shadowed_by_a_let_forwards_the_lets_call() {
        let source_text = concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors.\n",
            "fn e() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}\n",
            "        result => {\n",
            "            let result = flush();\n",
            "            result?;\n",
            "        }\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: \"[`write`]'s errors\" names a function whose errors `e` never forwards",
                "13:19: `e` forwards errors from `flush`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`flush`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn tail_catch_all_arms_and_err_arm_forwarding_are_unchanged() {
        let source_text = concat!(
            "/// Removes the file.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`std::fs::remove_file`]'s errors.\n",
            "/// * [`write`]'s errors.\n",
            "fn remove(p: &Path) -> std::io::Result<()> {\n",
            "    match write() {\n",
            "        Ok(()) => {}\n",
            "        Err(error) => return Err(error),\n",
            "    }\n",
            "    match std::fs::remove_file(p) {\n",
            "        Err(e) if e.kind() == NotFound => Ok(()),\n",
            "        r => r,\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn errors_section_of_an_async_fn_returning_nothing_is_stale() {
        let source_text = concat!(
            "/// Fails the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "pub async fn fail(msg: String) {\n",
            "    if let Err(e) = update(&msg).await {\n",
            "        tracing::error!(error = ?e, \"failed\");\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            ["3:1: `fail` returns nothing, so it can't fail; remove its `# Errors` section",]
        );
    }

    #[test]
    fn errors_sections_of_unit_never_future_and_trait_fns_are_stale() {
        let source_text = concat!(
            "/// Stops.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Stopped`] if stopped.\n",
            "fn unit() -> () {}\n",
            "\n",
            "/// Exits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Stopped`] if stopped.\n",
            "fn never() -> ! {\n",
            "    std::process::exit(1)\n",
            "}\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn future() -> impl Future<Output = ()> + Send {\n",
            "    async {}\n",
            "}\n",
            "\n",
            "trait Job {\n",
            "    /// Fails the job.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Forwarded from calls\n",
            "    ///\n",
            "    /// * [`update`]'s errors.\n",
            "    fn fail(&self);\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "3:1: `unit` returns nothing, so it can't fail; remove its `# Errors` section",
                "12:1: `never` never returns, so it can't fail; remove its `# Errors` section",
                "23:1: `future` returns nothing, so it can't fail; remove its `# Errors` section",
                "35:5: `fail` returns nothing, so it can't fail; remove its `# Errors` section",
            ]
        );
    }

    #[test]
    fn errors_sections_of_other_fns_returning_no_result_stay_unchecked() {
        let source_text = concat!(
            "/// Finds.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn option() -> Option<u8> { None }\n",
            "\n",
            "/// Finds.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn alias() -> Unit {}\n",
            "\n",
            "/// Polls.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn poll() -> Poll<Result<(), Error>> { Poll::Pending }\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn boxed() -> Pin<Box<dyn Future<Output = ()>>> { Box::pin(async {}) }\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn opaque() -> impl Future { async {} }\n",
            "\n",
            "/// Drains.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn other_output() -> impl Future<Output = Option<u8>> { async { None } }\n",
            "\n",
            "/// Does nothing.\n",
            "fn plain() {}\n",
            "\n",
            "/// Does nothing.\n",
            "///\n",
            "/// # Errors:\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "fn misspelled() {}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn stale_section_finding_names_the_headers_level() {
        let source_text = concat!(
            "/// Fails the job.\n",
            "///\n",
            "/// ## Errors\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "pub fn fail(msg: String) {\n",
            "    log(&msg);\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            ["3:1: `fail` returns nothing, so it can't fail; remove its `## Errors` section",]
        );
    }

    #[test]
    fn a_closures_return_value_is_a_target_and_free_text_may_name_the_targets() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::Other`].\n",
            "pub fn run3() -> Result<(), Error> {\n",
            "    load().map_err(|err| {\n",
            "        if is_missing(&err) {\n",
            "            return Error::NotFound;\n",
            "        }\n",
            "        Error::Other\n",
            "    })?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, mapped into [`Error::NotFound`] when the item is missing \
             and into\n",
            "///   [`Error::Other`] otherwise.\n",
            "pub fn run3_fixed() -> Result<(), Error> {\n",
            "    load().map_err(|err| {\n",
            "        if is_missing(&err) {\n",
            "            return Error::NotFound;\n",
            "        }\n",
            "        Error::Other\n",
            "    })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run3` forwards errors from `load` in more than one way (mapped into \
                 [`Error::Other`] and mapped into [`Error::NotFound`]), which takes no `as` \
                 clause, but its bullet says \", as [`Error::Other`]\"; write \"* [`load`]'s \
                 errors.\"",
            ]
        );
    }

    #[test]
    fn a_conversion_branch_is_a_target_of_its_own() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::NotFound`].\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    load().map_err(|err| if is_missing(&err) { Error::NotFound } else { err.into() \
             })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` forwards errors from `load` in more than one way (mapped into \
                 [`Error::NotFound`] and mapped another way), which takes no `as` clause, but its \
                 bullet says \", as [`Error::NotFound`]\"; write \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn an_early_return_defeats_the_conversion_shortcut() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error`].\n",
            "pub fn early_return() -> Result<(), Error> {\n",
            "    load().map_err(|err| {\n",
            "        if is_missing(&err) {\n",
            "            return Error::NotFound;\n",
            "        }\n",
            "        err.into()\n",
            "    })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `early_return` forwards errors from `load` in more than one way (mapped \
                 into [`Error::NotFound`] and mapped another way), which takes no `as` clause, \
                 but its bullet says \", as [`Error`]\"; write \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn the_or_list_of_a_match_closure_is_rejected() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::NotFound`] or [`Error::Other`].\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    load().map_err(|err| match err.kind() {\n",
            "        Kind::Missing => Error::NotFound,\n",
            "        _ => Error::Other,\n",
            "    })\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` forwards errors from `load` in more than one way (mapped into \
                 [`Error::NotFound`] and mapped into [`Error::Other`]), which takes no `as` \
                 clause, but its bullet says \", as [`Error::NotFound`] or [`Error::Other`]\"; \
                 write \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_mapper_fn_with_a_return_takes_no_as_clause() {
        let source_text = concat!(
            "/// Inserts a row.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`insert`]'s errors, as [`Error::Timeout`] or [`Error::PayloadRejected`].\n",
            "pub fn insert_row(row: Row) -> Result<(), Error> {\n",
            "    insert(row).map_err(classify)\n",
            "}\n",
            "\n",
            "fn classify(error: DbError) -> Error {\n",
            "    if error.is_too_large() {\n",
            "        return Error::PayloadRejected;\n",
            "    }\n",
            "    Error::Timeout\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `insert_row` forwards errors from `insert` in more than one way (mapped \
                 into [`Error::Timeout`] and mapped into [`Error::PayloadRejected`]), which takes \
                 no `as` clause, but its bullet says \", as [`Error::Timeout`] or \
                 [`Error::PayloadRejected`]\"; write \"* [`insert`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_missing_bullet_of_a_multi_target_mapping_takes_no_as_clause() {
        let source_text = concat!(
            "/// Inserts a row.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Empty`] if `row` is empty.\n",
            "pub fn insert_row(row: Row) -> Result<(), Error> {\n",
            "    if row.is_empty() {\n",
            "        return Err(Error::Empty);\n",
            "    }\n",
            "    insert(row).map_err(classify)\n",
            "}\n",
            "\n",
            "fn classify(error: DbError) -> Error {\n",
            "    if error.is_too_large() {\n",
            "        return Error::PayloadRejected;\n",
            "    }\n",
            "    Error::Timeout\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:5: `insert_row` forwards errors from `insert` in more than one way (mapped \
                 into [`Error::Timeout`] and mapped into [`Error::PayloadRejected`]), but \
                 `Forwarded from calls` has no bullet for it; add \"* [`insert`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn one_target_through_branches_returns_diverging_arms_and_conversions_keeps_its_as_clause() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::Load`].\n",
            "/// * [`store`]'s errors, as [`Error::Store`].\n",
            "/// * [`send`]'s errors, as [`Error`].\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    load().map_err(|err| {\n",
            "        if err.is_fatal() {\n",
            "            return Error::Load(err.to_string());\n",
            "        }\n",
            "        Error::Load(String::new())\n",
            "    })?;\n",
            "    send().map_err(|err| err.into())?;\n",
            "    store().map_err(|err| match err.kind() {\n",
            "        Kind::Io => Error::Store(err),\n",
            "        _ => unreachable!(),\n",
            "    })\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn a_one_target_mapper_without_an_as_clause_is_told_to_add_it() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    load().map_err(|err| Error::Load(err))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` maps errors from `load` into [`Error::Load`], but its bullet has no \
                 `as` clause; write \"* [`load`]'s errors, as [`Error::Load`].\"",
            ]
        );
    }

    #[test]
    fn a_let_closure_passed_as_a_mapper_reads_its_returns() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::NotFound`] or [`Error::Other`].\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    let to_error = |err: Inner| {\n",
            "        if err.is_missing() {\n",
            "            return Error::NotFound;\n",
            "        }\n",
            "        Error::Other\n",
            "    };\n",
            "    load().map_err(to_error)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` forwards errors from `load` in more than one way (mapped into \
                 [`Error::Other`] and mapped into [`Error::NotFound`]), which takes no `as` \
                 clause, but its bullet says \", as [`Error::NotFound`] or [`Error::Other`]\"; \
                 write \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn an_err_arm_mapped_by_a_multi_target_helper_takes_no_as_clause() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::A`] or [`Error::B`].\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    match load() {\n",
            "        Ok(()) => Ok(()),\n",
            "        Err(e) => Err(to_error(e)),\n",
            "    }\n",
            "}\n",
            "\n",
            "fn to_error(e: Inner) -> Error {\n",
            "    if e.is_a() { Error::A } else { Error::B }\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` forwards errors from `load` in more than one way (mapped into \
                 [`Error::A`] and mapped into [`Error::B`]), which takes no `as` clause, but its \
                 bullet says \", as [`Error::A`] or [`Error::B`]\"; write \"* [`load`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_join_error_mapped_by_a_multi_target_closure_takes_no_as_clause() {
        let source_text = concat!(
            "/// Joins the worker.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`], as [`Error::Panicked`] or [`Error::Cancelled`], if \
             the task fails.\n",
            "pub async fn join_listed() -> Result<(), Error> {\n",
            "    let handle = tokio::spawn(async { work() });\n",
            "    handle\n",
            "        .await\n",
            "        .map_err(|e| if e.is_panic() { Error::Panicked } else { Error::Cancelled \
             })?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Joins the worker.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`tokio::task::JoinError`] if the task fails, mapped into [`Error::Panicked`] \
             or\n",
            "///   [`Error::Cancelled`].\n",
            "pub async fn join_fixed() -> Result<(), Error> {\n",
            "    let handle = tokio::spawn(async { work() });\n",
            "    handle\n",
            "        .await\n",
            "        .map_err(|e| if e.is_panic() { Error::Panicked } else { Error::Cancelled \
             })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `join_listed` returns [`tokio::task::JoinError`] directly, mapped in more \
                 than one way (mapped into [`Error::Panicked`] and mapped into \
                 [`Error::Cancelled`]), which takes no `as` clause, but its bullet says \", as \
                 [`Error::Panicked`] or [`Error::Cancelled`]\"; write \"* \
                 [`tokio::task::JoinError`] if ...\"",
            ]
        );
    }

    #[test]
    fn errors_unwrapped_under_a_multi_target_mapper_take_no_as_clause() {
        let source_text = concat!(
            "/// Loads with retries.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner::Empty`] if `id` is 0.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "/// * [`retry`]'s errors.\n",
            "pub fn run(id: u64) -> Result<(), Error> {\n",
            "    retry(|| {\n",
            "        if id == 0 {\n",
            "            return Err(Inner::Empty);\n",
            "        }\n",
            "        load(id)\n",
            "    })\n",
            "    .map_err(to_error)\n",
            "}\n",
            "\n",
            "fn to_error(e: Inner) -> Error {\n",
            "    if e.is_a() { Error::A } else { Error::B }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn a_head_for_a_variant_that_a_multi_target_mapper_builds_is_reported_for_removal() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::NotFound`] if the item is missing.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    load().map_err(|e| if e.is_missing() { Error::NotFound } else { Error::Other \
             })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Error::NotFound`] is what `run` maps `load`'s errors into, which \"* \
                 [`load`]'s errors.\" documents under `Forwarded from calls`; remove the bullet",
            ]
        );
    }

    #[test]
    fn a_conversion_names_one_target() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::A`] or [`Error::B`].\n",
            "/// * [`store`]'s errors, as [`Error`].\n",
            "pub fn run() -> Result<(), Error> {\n",
            "    load().map_err(Into::into)?;\n",
            "    store().map_err(Into::into)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `run` converts errors from `load` into [`Error`], but its bullet says \", \
                 as [`Error::A`] or [`Error::B`]\", which names more than one target; write \"* \
                 [`load`]'s errors, as [`Error`].\"",
            ]
        );
    }

    #[test]
    fn an_unresolved_mapper_takes_one_unchecked_target() {
        let source_text = concat!(
            "/// Sends.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`send`]'s errors, as [`Status`].\n",
            "/// * [`recv`]'s errors, as [`Status`] or [`Other`].\n",
            "pub fn run() -> Result<(), Status> {\n",
            "    send().map_err(other::to_status)?;\n",
            "    recv().map_err(other::to_status)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:1: `run` maps errors from `recv` with `other::to_status`, which `errors-doc` \
                 can't resolve, but its bullet says \", as [`Status`] or [`Other`]\", which names \
                 more than one target; write \"* [`recv`]'s errors, as [..].\", naming what the \
                 errors become in place of `[..]`",
            ]
        );
    }

    #[test]
    fn a_built_variant_beside_an_unresolved_call_or_a_passed_on_error_is_more_than_one_target() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::NotFound`].\n",
            "pub fn unknown_branch() -> Result<(), Error> {\n",
            "    load().map_err(|err| if is_missing(&err) { Error::NotFound } else { \
             other::convert(err) })\n",
            "}\n",
            "\n",
            "/// Stores.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`store`]'s errors, as [`Error::NotFound`].\n",
            "pub fn identity_branch() -> Result<(), Error> {\n",
            "    store().map_err(|err| if is_missing(&err) { Error::NotFound } else { err })\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `unknown_branch` forwards errors from `load` in more than one way (mapped \
                 into [`Error::NotFound`] and mapped another way), which takes no `as` clause, \
                 but its bullet says \", as [`Error::NotFound`]\"; write \"* [`load`]'s errors.\"",
                "18:1: `identity_branch` forwards errors from `store` in more than one way \
                 (mapped into [`Error::NotFound`] and mapped another way), which takes no `as` \
                 clause, but its bullet says \", as [`Error::NotFound`]\"; write \"* [`store`]'s \
                 errors.\"",
            ]
        );
    }

    #[test]
    fn a_pass_through_helper_with_a_return_keeps_its_rule() {
        let source_text = concat!(
            "/// Inserts a row.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`DbError::PayloadRejected`] if the row is too large.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`insert`]'s errors.\n",
            "pub fn insert_row(row: Row) -> Result<(), DbError> {\n",
            "    insert(row).map_err(classify)\n",
            "}\n",
            "\n",
            "fn classify(error: DbError) -> DbError {\n",
            "    if error.is_too_large() {\n",
            "        return DbError::PayloadRejected;\n",
            "    }\n",
            "    error\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn an_error_factory_reads_no_return() {
        let source_text = concat!(
            "/// Checks.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::B`] if the check fails.\n",
            "pub fn check(x: bool) -> Result<(), Error> {\n",
            "    let fail = || {\n",
            "        if x {\n",
            "            return Error::A;\n",
            "        }\n",
            "        Error::B\n",
            "    };\n",
            "    Err(fail())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn a_multi_target_mapping_beside_an_unmapped_forward_lists_every_way() {
        let source_text = concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Error::Other`].\n",
            "pub fn mixed() -> Result<(), Error> {\n",
            "    load()?;\n",
            "    load().map_err(|err| if is_missing(&err) { Error::NotFound } else { Error::Other \
             })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `mixed` forwards errors from `load` in more than one way (unmapped, mapped \
                 into [`Error::NotFound`] and mapped into [`Error::Other`]), which takes no `as` \
                 clause, but its bullet says \", as [`Error::Other`]\"; write \"* [`load`]'s \
                 errors.\"",
            ]
        );
    }

    #[test]
    fn a_trait_contracts_as_clause_names_one_target() {
        let source_text = concat!(
            "pub trait Store {\n",
            "    /// Loads.\n",
            "    ///\n",
            "    /// # Errors\n",
            "    ///\n",
            "    /// ## Returned directly\n",
            "    ///\n",
            "    /// * [`Inner::Bad`], as [`Error::A`] or [`Error::B`], if bad.\n",
            "    fn load(&self) -> Result<(), Error>;\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "8:5: an `as` clause names one target, but \"[`Inner::Bad`], as [`Error::A`] or \
                 [`Error::B`]\" names more than one; write \"* [`Inner::Bad`] if ...\" and name \
                 the targets in the free text",
            ]
        );
    }

    #[test]
    fn a_head_written_for_ensure_documents_no_context_call() {
        let source_text = concat!(
            "use anyhow::Context;\n",
            "\n",
            "/// Loads the config.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if `enabled` is false.\n",
            "fn load(enabled: bool, path: &std::path::Path) -> anyhow::Result<String> {\n",
            "    anyhow::ensure!(enabled, \"disabled\");\n",
            "    let text = std::fs::read_to_string(path).context(\"failed to read\")?;\n",
            "    Ok(text)\n",
            "}\n",
            "\n",
            "/// Loads the config.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if `enabled` is false.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`std::fs::read_to_string`]'s errors.\n",
            "fn load_fixed(enabled: bool, path: &std::path::Path) -> anyhow::Result<String> {\n",
            "    anyhow::ensure!(enabled, \"disabled\");\n",
            "    let text = std::fs::read_to_string(path).context(\"failed to read\")?;\n",
            "    Ok(text)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:71: `load` forwards errors from `std::fs::read_to_string`, but `Forwarded \
                 from calls` has no bullet for it; add \"* [`std::fs::read_to_string`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn an_option_callee_under_a_context_is_a_forward() {
        let source_text = concat!(
            "use anyhow::{Context, Result};\n",
            "\n",
            "fn find(id: u64) -> Option<u64> {\n",
            "    (id != 0).then_some(id)\n",
            "}\n",
            "\n",
            "/// Finds the entry.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if no entry has `id`.\n",
            "fn by_head(id: u64) -> Result<u64> {\n",
            "    find(id).with_context(|| format!(\"no entry {id}\"))\n",
            "}\n",
            "\n",
            "/// Finds the entry.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`find`]'s errors, when no entry has `id`.\n",
            "fn by_call(id: u64) -> Result<u64> {\n",
            "    find(id).with_context(|| format!(\"no entry {id}\"))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "15:5: `by_head` forwards errors from `find`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`find`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn a_context_on_var_os_needs_its_call_bullet() {
        let source_text = concat!(
            "use anyhow::Context;\n",
            "use anyhow::Result;\n",
            "\n",
            "/// Connects to the server.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if `SERVER_URL` isn't set.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`connect`]'s errors.\n",
            "fn connect_from_env() -> Result<Connection> {\n",
            "    let url = std::env::var_os(\"SERVER_URL\").context(\"`SERVER_URL` isn't \
             set\")?;\n",
            "    connect(&url).context(\"failed to connect\")\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "16:79: `connect_from_env` forwards errors from `std::env::var_os`, but \
                 `Forwarded from calls` has no bullet for it; add \"* [`std::env::var_os`]'s \
                 errors.\"",
            ]
        );
    }

    #[test]
    fn bound_calls_and_err_arm_contexts_are_forwards_and_heads_document_built_errors() {
        let source_text = concat!(
            "use anyhow::Context;\n",
            "\n",
            "/// Reads the file.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if reading or parsing fails.\n",
            "fn read(path: &std::path::Path) -> anyhow::Result<Config> {\n",
            "    let result = std::fs::read_to_string(path);\n",
            "    let text = result.context(\"failed to read\")?;\n",
            "    match parse(&text) {\n",
            "        Ok(config) => Ok(config),\n",
            "        Err(err) => Err(err.context(\"failed to parse\")),\n",
            "    }\n",
            "}\n",
            "\n",
            "/// Starts the server.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if:\n",
            "///   * `port` is 0;\n",
            "///   * `host` is empty;\n",
            "///   * `name` is [`None`]; or\n",
            "///   * the mode is unknown.\n",
            "fn start(host: &str, port: u16, name: Option<&str>, mode: u8) -> anyhow::Result<()> \
             {\n",
            "    if port == 0 {\n",
            "        anyhow::bail!(\"port 0 is not allowed\");\n",
            "    }\n",
            "    anyhow::ensure!(!host.is_empty(), \"the host is empty\");\n",
            "    let _name = name.ok_or_else(|| anyhow::anyhow!(\"no name\"))?;\n",
            "    if mode > 2 {\n",
            "        return Err(anyhow::anyhow!(\"unknown mode {mode}\"));\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:48: `read` forwards errors from `std::fs::read_to_string`, but `Forwarded \
                 from calls` has no bullet for it; add \"* [`std::fs::read_to_string`]'s errors.\"",
                "13:11: `read` forwards errors from `parse`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`parse`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn anyhow_fns_take_no_as_clause_and_typed_fns_keep_their_context_rule() {
        let source_text = concat!(
            "use anyhow::Context;\n",
            "\n",
            "/// Reads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`std::fs::read_to_string`]'s errors, as [`anyhow::Error`].\n",
            "fn read(path: &std::path::Path) -> anyhow::Result<String> {\n",
            "    std::fs::read_to_string(path).context(\"failed to read\")\n",
            "}\n",
            "\n",
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "fn run() -> anyhow::Result<()> {\n",
            "    load().map_err(|err| if is_missing(&err) { Error::NotFound } else { Error::Other \
             })?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Reads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`std::fs::read_to_string`]'s errors, as [`anyhow::Error`].\n",
            "fn read_typed(path: &std::path::Path) -> Result<String, Error> {\n",
            "    let text = std::fs::read_to_string(path).context(\"failed to read\")?;\n",
            "    Ok(text)\n",
            "}\n",
            "\n",
            "/// Unwraps the ID.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`anyhow::Error`] if `id` is [`None`].\n",
            "fn unwrap_id(id: Option<u64>) -> anyhow::Result<u64> {\n",
            "    id.context(\"no ID\")\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:1: `read` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`std::fs::read_to_string`]'s errors, as [`anyhow::Error`]\" has one; write \
                 \"* [`std::fs::read_to_string`]'s errors.\"",
            ]
        );
    }

    #[test]
    fn every_context_on_a_call_in_an_anyhow_fn_needs_the_call_bullet() {
        let anyhow_fn = |calls: &[&str], body: &str| {
            subject(&["[`anyhow::Error`] if loading fails."], calls, body)
                .replace("Result<(), Error>", "anyhow::Result<()>")
        };
        for (body, position) in
            [
                ("    load().context(\"c\")?;\n    Ok(())", "9:24"),
                ("    load().with_context(|| \"c\")?;\n    Ok(())", "9:32"),
                ("    load().await.context(\"c\")?;\n    Ok(())", "9:30"),
                (
                    "    let result = load();\n    result.context(\"c\")?;\n    Ok(())",
                    "10:24",
                ),
                (
                    "    let Err(e) = load() else {\n        return Ok(());\n    };\n    \
                     Err(e).context(\"c\")",
                    "9:18",
                ),
                (
                    "    match load() {\n        Ok(()) => Ok(()),\n        Err(e) => \
                     Err(e.context(\"c\")),\n    }",
                    "9:11",
                ),
                (
                    "    if let Err(e) = load() {\n        anyhow::bail!(e);\n    }\n    Ok(())",
                    "9:21",
                ),
                (
                    "    if let Err(e) = load() {\n        return Err(anyhow::anyhow!(e));\n    \
                     }\n    Ok(())",
                    "9:21",
                ),
                (
                    "    match load() {\n        Err(e) if e.is_retryable() => Ok(()),\n        \
                     result => result.context(\"c\"),\n    }",
                    "9:11",
                ),
            ]
        {
            assert_eq!(
                checked(&anyhow_fn(&[], body)),
                [format!(
                    "{position}: `subject` forwards errors from `load`, but `Forwarded from \
                     calls` has no bullet for it; add \"* [`load`]'s errors.\""
                )],
                "`{body}`"
            );
            assert_eq!(
                checked(&anyhow_fn(&["[`load`]'s errors."], body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
        for (body, column) in [
            ("    retry(|| load().context(\"c\"))?;\n    Ok(())", 34),
            (
                "    retry(|| -> Result<(), Error> { load() }).context(\"c\")?;\n    Ok(())",
                60,
            ),
        ] {
            assert_eq!(
                checked(&anyhow_fn(&[], body)),
                ["retry", "load"].map(|callee| format!(
                    "9:{column}: `subject` forwards errors from `{callee}`, but `Forwarded from \
                     calls` has no bullet for it; add \"* [`{callee}`]'s errors.\""
                )),
                "`{body}`"
            );
            assert_eq!(
                checked(&anyhow_fn(
                    &["[`load`]'s errors.", "[`retry`]'s errors."],
                    body
                )),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn contexts_outside_anyhow_fns_keep_their_as_clause() {
        let body = "    let text = load().context(\"c\")?;\n    Ok(text)";
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`]'s errors, as [`anyhow::Error`]."],
                body
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&subject(&[], &["[`load`]'s errors."], body)),
            [
                "7:1: `subject` wraps errors from `load` in an [`anyhow::Error`], but its bullet \
                 has no `as` clause; write \"* [`load`]'s errors, as [`anyhow::Error`].\""
            ]
        );
    }

    #[test]
    fn as_clauses_naming_more_than_one_target_are_reported_for_each_requirement() {
        assert_eq!(
            checked(&subject(
                &["[`DbError::Corrupted`], as [`Error::Db`] or [`Error::Io`], if corrupted."],
                &[],
                "    Err(DbError::Corrupted.into())"
            )),
            [
                "7:1: `subject` returns [`DbError::Corrupted`] directly, converted into \
                 [`Error`], but its bullet says \", as [`Error::Db`] or [`Error::Io`]\", which \
                 names more than one target; write \"* [`DbError::Corrupted`], as [`Error`], if \
                 ...\""
            ]
        );
        let mapped = "    load().map_err(Error::Io)";
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`]'s errors, as [`Error::Io`] or [`Error::Db`]."],
                mapped
            )),
            [
                "7:1: `subject` maps errors from `load` into [`Error::Io`], but its bullet says \
                 \", as [`Error::Io`] or [`Error::Db`]\", which names more than one target; write \
                 \"* [`load`]'s errors, as [`Error::Io`].\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &[],
                &["[`load`]'s errors, as [`Error::Io`] or [`Error::Io`]."],
                mapped
            )),
            [
                "7:1: `subject` maps errors from `load` into [`Error::Io`], but its bullet says \
                 \", as [`Error::Io`] or [`Error::Io`]\", which names more than one target; write \
                 \"* [`load`]'s errors, as [`Error::Io`].\""
            ]
        );
    }

    #[test]
    fn a_direct_error_mapped_in_several_ways_lists_them() {
        let body = "    let handle = tokio::spawn(async { work() });\n    handle\n        \
                    .await\n        .map_err(|e| if e.is_panic() { Error::Panicked } else { \
                    e.into() })?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], body)),
            [
                "8:76: `subject` returns [`tokio::task::JoinError`] directly, mapped in more than \
                 one way (mapped into [`Error::Panicked`] and mapped another way), but `Returned \
                 directly` has no bullet for it; add \"* [`tokio::task::JoinError`] if ...\""
            ]
        );
        assert_eq!(
            checked(&subject(
                &["[`tokio::task::JoinError`] if the task fails."],
                &[],
                body
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn trait_contracts_with_one_target_or_in_anyhow_fns_keep_their_findings() {
        let contract = |bullet: &str, return_type: &str| {
            format!(
                "pub trait Store {{\n    /// Loads.\n    ///\n    /// # Errors\n    ///\n    /// \
                 ## Returned directly\n    ///\n    /// * {bullet}\n    fn load(&self) -> \
                 {return_type};\n}}\n"
            )
        };
        assert_eq!(
            checked(&contract(
                "[`Inner::Bad`], as [`Error::A`], if bad.",
                "Result<(), Error>"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&contract(
                "[`Inner::Bad`] if bad, mapped into [`Error::A`] or [`Error::B`].",
                "Result<(), Error>"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&contract(
                "[`Inner::Bad`], as [`Error::A`] or [`Error::B`], if bad.",
                "anyhow::Result<()>"
            )),
            [
                "8:5: `load` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`Inner::Bad`], as [`Error::A`] or [`Error::B`]\" has one; write \"* \
                 [`Inner::Bad`] if ...\""
            ]
        );
    }

    #[test]
    fn a_multi_target_mapping_in_an_anyhow_fn_keeps_the_plain_message() {
        let body = "    load()?;\n    load().map_err(|e| if e.a() { Error::A } else { Error::B \
                    })?;\n    Ok(())";
        assert_eq!(
            checked(&subject(&[], &[], body).replace("Result<(), Error>", "anyhow::Result<()>")),
            [
                "5:11: `subject` forwards errors from `load`, but `Forwarded from calls` has no \
                 bullet for it; add \"* [`load`]'s errors.\""
            ]
        );
    }

    #[test]
    fn a_head_for_a_target_of_a_direct_error_mapped_in_several_ways_names_the_error() {
        let body = "    let handle = tokio::spawn(async { work() });\n    \
                    handle.await.map_err(|e| if e.is_panic() { Error::Panicked } else { \
                    Error::Cancelled })?;\n    Ok(())";
        assert_eq!(
            checked(&subject(
                &["[`Error::Panicked`] if the task panics."],
                &[],
                body
            )),
            [
                "7:1: [`Error::Panicked`] is what `subject` maps [`tokio::task::JoinError`] into; \
                 replace the bullet with \"* [`tokio::task::JoinError`] if ...\""
            ]
        );
    }

    #[test]
    fn builder_issue_example_reports_the_stale_head_and_the_missing_bullet() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Other::Mongo`] if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: [`Other::Mongo`] is documented under `Returned directly`, but `wait2` never \
                 returns it directly; remove the bullet, or document the call that returns it \
                 under `Forwarded from calls`",
                "17:16: `wait2` returns the error that `not_found` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`Error`] returned from `not_found` if \
                 ...\"",
            ]
        );
    }

    #[test]
    fn builder_parameter_bullet_takes_the_fns_error_type_and_a_code_span() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from `not_found` if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn builder_bullet_in_the_old_form_naming_the_error_type_is_told_to_add_the_clause() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `wait2` returns the error that `not_found` builds, but its bullet has no \
                 `returned from` clause; write \"* [`Error`] returned from `not_found` if ...\"",
            ]
        );
    }

    #[test]
    fn builder_bullet_in_the_old_form_naming_a_variant_is_told_to_add_the_clause() {
        let source_text = concat!(
            "pub enum Error { NotFound }\n",
            "\n",
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::NotFound`] if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:1: `wait2` returns the error that `not_found` builds, but its bullet has no \
                 `returned from` clause; write \"* [`Error`] returned from `not_found` if ...\"",
            ]
        );
    }

    #[test]
    fn builder_bullet_whose_head_isnt_the_fns_error_type_is_reported() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Other::Mongo`] returned from `not_found` if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `wait2` returns the error that `not_found` builds, of type [`Error`], but \
                 its bullet names [`Other::Mongo`]; write \"* [`Error`] returned from `not_found` \
                 if ...\"",
            ]
        );
    }

    #[test]
    fn builder_bullet_may_name_a_variant_of_the_fns_error_type() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::NotFound`] returned from `not_found` if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn builder_bullet_naming_another_callable_gets_one_finding() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from `read` if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `wait2` returns the error that `not_found` builds, but its bullet says \
                 \"returned from `read`\"; write \"* [`Error`] returned from `not_found` if ...\"",
            ]
        );
    }

    #[test]
    fn returned_from_without_a_callable_gets_only_a_format_finding() {
        let source_text = concat!(
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from the callback if the job doesn't exist.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn wait2(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let Some(v) = read()? else {\n",
            "        return Err(not_found());\n",
            "    };\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `returned from` names the callable that builds the error; follow it with a \
                 parameter in a code span or a link to a function, such as \"* [`Error`] returned \
                 from `not_found` if ...\"",
            ]
        );
    }

    #[test]
    fn converted_builder_errors_take_the_declared_output_type() {
        let source_text = concat!(
            "/// Finds a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Inner`] returned from `not_found` if the value is missing.\n",
            "/// * [`Inner`] returned from `too_large`, as [`Error`], if the value is too large.\n",
            "pub fn find(\n",
            "    id: u32,\n",
            "    not_found: impl FnOnce(u32) -> Inner,\n",
            "    too_large: impl FnOnce() -> Inner,\n",
            ") -> Result<u32, Error> {\n",
            "    let v = lookup(id).ok_or_else(|| not_found(id))?;\n",
            "    if v > 9 {\n",
            "        return Err(too_large().into());\n",
            "    }\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn converted_builder_errors_report_the_head_and_the_missing_as_clause() {
        let source_text = concat!(
            "/// Finds a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from `not_found` if the value is missing.\n",
            "/// * [`Inner`] returned from `too_large` if the value is too large.\n",
            "pub fn find(\n",
            "    id: u32,\n",
            "    not_found: impl FnOnce(u32) -> Inner,\n",
            "    too_large: impl FnOnce() -> Inner,\n",
            ") -> Result<u32, Error> {\n",
            "    let v = lookup(id).ok_or_else(|| not_found(id))?;\n",
            "    if v > 9 {\n",
            "        return Err(too_large().into());\n",
            "    }\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `find` returns the error that `not_found` builds, of type [`Inner`], but \
                 its bullet names [`Error`]; write \"* [`Inner`] returned from `not_found` if \
                 ...\"",
                "8:1: `find` returns the error that `too_large` builds, converted into [`Error`], \
                 but its bullet has no `as` clause; write \"* [`Inner`] returned from \
                 `too_large`, as [`Error`], if ...\"",
            ]
        );
    }

    #[test]
    fn builders_of_other_files_are_linked_and_matched_through_use_items() {
        let source_text = concat!(
            "use crate::errors;\n",
            "\n",
            "/// Finds a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`ExecutorError::NotFound`] returned from [`errors::not_found`] if `id` is \
             zero.\n",
            "/// * [`ExecutorError`] returned from [`ExecutorError::incompatible_version`] if \
             `id` is one.\n",
            "/// * [`errors::Missing`] returned from [`errors::missing`] if the value is \
             missing.\n",
            "pub fn find(id: u32) -> Result<u32, ExecutorError> {\n",
            "    if id == 0 {\n",
            "        return Err(errors::not_found(id));\n",
            "    }\n",
            "    if id == 1 {\n",
            "        return Err(ExecutorError::incompatible_version(id, 2));\n",
            "    }\n",
            "    let v = lookup(id).ok_or_else(|| errors::missing(id))?;\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn old_heads_of_builders_of_other_files_are_reported_at_the_bullets() {
        let source_text = concat!(
            "use crate::errors;\n",
            "\n",
            "/// Finds a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`ExecutorError`] if `id` is zero.\n",
            "/// * [`ExecutorError::IncompatibleVersion`] if `id` is one.\n",
            "pub fn find(id: u32) -> Result<u32, ExecutorError> {\n",
            "    if id == 0 {\n",
            "        return Err(errors::not_found(id));\n",
            "    }\n",
            "    if id == 1 {\n",
            "        return Err(ExecutorError::incompatible_version(id, 2));\n",
            "    }\n",
            "    let v = lookup(id).ok_or_else(|| errors::missing(id))?;\n",
            "    Ok(v)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "9:1: `find` returns the error that `errors::not_found` builds, but its bullet \
                 has no `returned from` clause; write \"* [`ExecutorError`] returned from \
                 [`errors::not_found`] if ...\"",
                "10:1: `find` returns the error that `ExecutorError::incompatible_version` \
                 builds, but its bullet has no `returned from` clause; write \"* \
                 [`ExecutorError`] returned from [`ExecutorError::incompatible_version`] if ...\"",
                "18:24: `find` returns the error that `errors::missing` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`<type>`] returned from \
                 [`errors::missing`] if ...\", with the type that `errors::missing` returns in \
                 place of `<type>`",
            ]
        );
    }

    #[test]
    fn one_old_head_documents_one_builder_and_the_next_one_is_missing() {
        let source_text = concat!(
            "/// Finds a job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Status`] if the job is missing or the store is closed.\n",
            "pub fn find(job: Option<u64>, is_closed: bool) -> Result<u64, Status> {\n",
            "    if is_closed {\n",
            "        return Err(Status::internal(\"closed\"));\n",
            "    }\n",
            "    job.ok_or_else(|| Status::not_found(\"job\"))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: `find` returns the error that `Status::internal` builds, but its bullet has \
                 no `returned from` clause; write \"* [`Status`] returned from \
                 [`Status::internal`] if ...\"",
                "12:9: `find` returns the error that `Status::not_found` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`Status`] returned from \
                 [`Status::not_found`] if ...\"",
            ]
        );
    }

    #[test]
    fn same_file_builders_let_closures_and_methods_keep_their_heads() {
        let source_text = concat!(
            "pub struct ExecutorError(u32);\n",
            "\n",
            "impl ExecutorError {\n",
            "    fn incompatible_version(found: u32) -> Self {\n",
            "        Self(found)\n",
            "    }\n",
            "}\n",
            "\n",
            "/// Loads a library.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`ExecutorError`] if the version is incompatible.\n",
            "pub fn load(version: u32) -> Result<u32, ExecutorError> {\n",
            "    if version != 1 {\n",
            "        return Err(ExecutorError::incompatible_version(version));\n",
            "    }\n",
            "    Ok(version)\n",
            "}\n",
            "\n",
            "/// Sends a message.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Transport`] if the channel is closed.\n",
            "/// * [`Error::Missing`] if `id` is zero.\n",
            "/// * [`Error::Corrupt`] if `id` is one.\n",
            "pub fn send(id: u32, reader: &Reader, not_found: impl Fn() -> Error) -> Result<u32, \
             Error> {\n",
            "    let not_found = || Error::Missing;\n",
            "    if reader.is_closed() {\n",
            "        return Err(transport_error(\"closed\"));\n",
            "    }\n",
            "    if id == 0 {\n",
            "        return Err(not_found());\n",
            "    }\n",
            "    if id == 1 {\n",
            "        return Err(reader.corrupt(id));\n",
            "    }\n",
            "    Ok(id)\n",
            "}\n",
            "\n",
            "fn transport_error(message: &str) -> Error {\n",
            "    Error::Transport(message.to_owned())\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn builders_passed_to_ok_or_else_by_name_or_reference_are_attributed() {
        let source_text = concat!(
            "pub enum Error { NotFound }\n",
            "\n",
            "/// Picks three values.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from `not_found` if the first or the second value is \
             missing.\n",
            "/// * [`Error`] returned from [`errors::missing`] if the third value is missing.\n",
            "pub fn pick(\n",
            "    values: &[Option<u32>; 3],\n",
            "    not_found: impl Fn() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let first = values[0].ok_or_else(&not_found)?;\n",
            "    let second = values[1].ok_or_else(|| not_found())?;\n",
            "    let third = values[2].ok_or_else(errors::missing)?;\n",
            "    Ok(first + second + third)\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn builders_passed_to_ok_or_else_without_a_bullet_are_missing() {
        let source_text = concat!(
            "/// Reads a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * `read`'s errors.\n",
            "pub fn read_value(\n",
            "    read: impl FnOnce() -> Result<Option<u32>, Error>,\n",
            "    not_found: impl FnOnce() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let v = read()?.ok_or_else(not_found)?;\n",
            "    lookup(v).ok_or_else(errors::too_large)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:21: `read_value` returns the error that `not_found` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`Error`] returned from `not_found` if \
                 ...\"",
                "13:15: `read_value` returns the error that `errors::too_large` builds, but \
                 `Returned directly` has no bullet for it; add \"* [`Error`] returned from \
                 [`errors::too_large`] if ...\"",
            ]
        );
    }

    #[test]
    fn err_arms_and_let_bound_builders_are_returned_from_their_builder() {
        let source_text = concat!(
            "/// Reads a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from `not_found` if the lookup failed.\n",
            "/// * [`Error`] returned from [`errors::too_large`] if the value is too large.\n",
            "pub fn read_value(\n",
            "    found: Result<u32, Other>,\n",
            "    not_found: impl Fn() -> Error,\n",
            ") -> Result<u32, Error> {\n",
            "    let error = errors::too_large(9);\n",
            "    match found {\n",
            "        Ok(v) if v > 9 => Err(error),\n",
            "        Ok(v) => Ok(v),\n",
            "        Err(_) => Err(not_found()),\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(checked(source_text), Vec::<String>::new());
    }

    #[test]
    fn builder_bullets_under_forwarded_from_calls_are_misplaced() {
        let source_text = concat!(
            "/// Loads a value.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Empty`] if returned from the cache without a value.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors, as [`Status`].\n",
            "/// * [`Error`] returned from `not_found` if the value is missing.\n",
            "pub fn load_value(id: u32, not_found: impl Fn() -> Error) -> Result<u32, Error> {\n",
            "    if id == 0 {\n",
            "        return Err(Error::Empty);\n",
            "    }\n",
            "    if id == 1 {\n",
            "        return Err(not_found());\n",
            "    }\n",
            "    load().map_err(|e| Status::internal(e.to_string()))?;\n",
            "    Ok(id)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "12:1: [`Error`] returned from `not_found` documents an error rather than a \
                 forwarded call; move it to `Returned directly`",
            ]
        );
    }

    #[test]
    fn builder_fns_in_a_code_span_are_told_to_link_it() {
        let source_text = concat!(
            "/// Checks a size.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from `too_large` if the size is over the limit.\n",
            "pub fn check(size: u32) -> Result<u32, Error> {\n",
            "    if size > 9 {\n",
            "        return Err(too_large(size));\n",
            "    }\n",
            "    Ok(size)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: a code span names a parameter, but `check` has no parameter `too_large`; \
                 link the function, as \"* [`Error`] returned from [`too_large`] if ...\"",
            ]
        );
    }

    #[test]
    fn builder_bullets_of_a_parameter_that_builds_no_returned_error_are_stale() {
        let source_text = concat!(
            "pub enum Error { Closed }\n",
            "\n",
            "/// Takes a connection.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::Closed`] if the pool is closed.\n",
            "/// * [`Error`] returned from `on_missing` if the pool is empty.\n",
            "pub fn take(is_closed: bool, on_missing: impl Fn() -> Error) -> Result<(), Error> {\n",
            "    if is_closed {\n",
            "        return Err(Error::Closed);\n",
            "    }\n",
            "    drop(on_missing);\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "10:1: \"[`Error`] returned from `on_missing`\" names `on_missing` as the builder \
                 of an error, but `take` returns no error that `on_missing` builds; remove the \
                 bullet, or, for a fn of this file or a `let` closure, name the variant it builds",
            ]
        );
    }

    #[test]
    fn builder_bullets_of_a_same_file_helper_are_stale_and_its_variant_is_missing() {
        let source_text = concat!(
            "pub enum Error {\n",
            "    Transport(String),\n",
            "}\n",
            "\n",
            "/// Sends a frame.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error`] returned from [`transport_error`] if the channel is closed.\n",
            "pub fn send(is_closed: bool) -> Result<(), Error> {\n",
            "    if is_closed {\n",
            "        return Err(transport_error(\"closed\"));\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "fn transport_error(message: &str) -> Error {\n",
            "    Error::Transport(message.to_owned())\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:1: \"[`Error`] returned from [`transport_error`]\" names `transport_error` as \
                 the builder of an error, but `send` returns no error that `transport_error` \
                 builds; remove the bullet, or, for a fn of this file or a `let` closure, name \
                 the variant it builds",
                "14:16: `send` returns [`Error::Transport`] directly, but `Returned directly` has \
                 no bullet for it; add \"* [`Error::Transport`] if ...\"",
            ]
        );
    }

    #[test]
    fn builders_of_another_type_in_a_fn_with_an_alias_result_are_suggested_with_their_type() {
        let source_text = concat!(
            "/// Reads a size.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`load`]'s errors.\n",
            "pub fn read_size(path: &Path) -> io::Result<u64> {\n",
            "    let size = load(path)?;\n",
            "    if size == 0 {\n",
            "        return Err(io::Error::other(\"empty\"));\n",
            "    }\n",
            "    Ok(size)\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "11:16: `read_size` returns the error that `io::Error::other` builds, but \
                 `Returned directly` has no bullet for it; add \"* [`io::Error`] returned from \
                 [`io::Error::other`] if ...\"",
            ]
        );
    }

    #[test]
    fn builder_bullets_and_anyhow_heads_document_their_own_errors_in_anyhow_fns() {
        const ANYHOW_HEAD: &str = "/// * [`anyhow::Error`] if `id` is one.\n";
        const BUILDER: &str =
            "/// * [`anyhow::Error`] returned from `not_found` if `id` is zero.\n";
        let source_text = |bullets: &str| {
            format!(
                "/// Checks a value.\n///\n/// # Errors\n///\n/// ## Returned \
                 directly\n///\n{bullets}pub fn check(id: u32, not_found: impl Fn() -> \
                 anyhow::Error) -> anyhow::Result<u32> {{\n    if id == 0 {{\n        return \
                 Err(not_found());\n    }}\n    anyhow::ensure!(id != 1, \"one\");\n    \
                 Ok(id)\n}}\n"
            )
        };
        assert_eq!(
            checked(&source_text(&format!("{ANYHOW_HEAD}{BUILDER}"))),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(BUILDER)),
            [
                "12:5: `check` returns [`anyhow::Error`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`anyhow::Error`] if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(ANYHOW_HEAD)),
            [
                "10:16: `check` returns the error that `not_found` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`anyhow::Error`] returned from \
                 `not_found` if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(&format!(
                "{ANYHOW_HEAD}/// * [`anyhow::Error`] returned from `not_found`, as [`Error`], if \
                 `id` is zero.\n"
            ))),
            [
                "8:1: `check` is an `anyhow` fn, whose bullets take no `as` clause, but \
                 \"[`anyhow::Error`] returned from `not_found`, as [`Error`]\" has one; write \"* \
                 [`anyhow::Error`] returned from `not_found` if ...\""
            ]
        );
    }

    #[test]
    fn builders_called_only_in_a_spawned_task_need_no_bullet_and_keep_theirs() {
        let source_text = |bullets: &str| {
            format!(
                "/// Starts a watcher.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// \
                 * [`Error::Closed`] if the pool is closed.\n{bullets}pub fn watch(is_closed: \
                 bool, on_missing: impl Fn() -> Error + Send + 'static) -> Result<(), Error> \
                 {{\n    if \
                 is_closed {{\n        return Err(Error::Closed);\n    }}\n    \
                 tokio::spawn(async move {{\n        if poll().is_none() {{\n            return \
                 Err(on_missing());\n        }}\n        Ok(())\n    }});\n    Ok(())\n}}\n"
            )
        };
        assert_eq!(checked(&source_text("")), Vec::<String>::new());
        assert_eq!(
            checked(&source_text(
                "/// * [`Error`] returned from `on_missing` if the watcher finds no job.\n"
            )),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(
                "/// * [`Error`] returned from `on_closed` if the watcher finds no job.\n"
            )),
            [
                "8:1: \"[`Error`] returned from `on_closed`\" names `on_closed` as the builder of \
                 an error, but `watch` returns no error that `on_closed` builds; remove the \
                 bullet, or, for a fn of this file or a `let` closure, name the variant it builds"
            ]
        );
    }

    #[test]
    fn one_builder_bullet_documents_every_site_and_each_type_takes_its_own() {
        const UNCHANGED: &str = "[`Inner`] returned from `not_found` if a value is missing.";
        const CONVERTED: &str =
            "[`Inner`] returned from `not_found`, as [`Error`], if the values are equal.";
        let source_text = |bullets: &[&str]| {
            format!(
                "/// Finds.\n///\n{}pub fn find(x: Option<u8>, y: Option<u8>, not_found: impl \
                 Fn() -> Inner) -> Result<u8, Error> {{\n    let a = \
                 x.ok_or_else(&not_found)?;\n    let b = y.ok_or_else(|| not_found())?;\n    if a \
                 == b {{\n        return Err(not_found().into());\n    }}\n    Ok(a)\n}}\n",
                errors_doc("", bullets, &[])
            )
        };
        assert_eq!(
            checked(&source_text(&[UNCHANGED, CONVERTED])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[CONVERTED, UNCHANGED])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&[UNCHANGED])),
            [
                "12:16: `find` returns the error that `not_found` builds, converted into \
                 [`Error`], but `Returned directly` has no bullet for it; add \"* [`Inner`] \
                 returned from `not_found`, as [`Error`], if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(&[
                UNCHANGED,
                "[`Inner`] returned from `not_found`, as [`Other`], if the values are equal."
            ])),
            [
                "8:1: `find` returns the error that `not_found` builds, converted into [`Error`], \
                 but its bullet says \", as [`Other`]\"; write \"* [`Inner`] returned from \
                 `not_found`, as [`Error`], if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(&[
                "[`Inner`], as [`Error`], if the values are equal.",
                "[`Inner`] if a value is missing.",
            ])),
            [
                "7:1: `find` returns the error that `not_found` builds, but its bullet has no \
                 `returned from` clause; write \"* [`Inner`] returned from `not_found` if ...\"",
                "8:1: `find` returns the error that `not_found` builds, converted into [`Error`], \
                 but its bullet has no `returned from` clause; write \"* [`Inner`] returned from \
                 `not_found`, as [`Error`], if ...\"",
            ]
        );
    }

    #[test]
    fn builder_bullets_and_plain_heads_document_only_their_own_kind() {
        let source_text = |bullets: &[&str]| {
            format!(
                "/// Sends.\n///\n{}pub fn send(id: u8, not_found: impl Fn() -> Error) -> \
                 Result<u8, Error> {{\n    if id == 0 {{\n        return Err(Error::Closed);\n    \
                 }}\n    if id == 1 {{\n        return Err(not_found());\n    }}\n    Ok(id)\n}}\n",
                errors_doc("", bullets, &[])
            )
        };
        assert_eq!(
            checked(&source_text(&[
                "[`Error::Closed`] if `id` is zero.",
                "[`Error`] returned from `not_found` if `id` is one."
            ])),
            Vec::<String>::new()
        );
        assert_eq!(
            checked(&source_text(&["[`Error::Closed`] if `id` is zero or one."])),
            [
                "13:16: `send` returns the error that `not_found` builds, but `Returned directly` \
                 has no bullet for it; add \"* [`Error`] returned from `not_found` if ...\""
            ]
        );
        assert_eq!(
            checked(&source_text(&[
                "[`Error::Closed`] returned from `not_found` if `id` is zero or one."
            ])),
            [
                "10:16: `send` returns [`Error::Closed`] directly, but `Returned directly` has no \
                 bullet for it; add \"* [`Error::Closed`] if ...\""
            ]
        );
    }

    #[test]
    fn heads_paired_with_a_call_are_no_old_builder_bullets() {
        let mapped = format!(
            "/// Sends.\n///\n{}pub fn send(id: u8, not_found: impl Fn() -> Error) -> Result<u8, \
             Error> {{\n    if id == 0 {{\n        return Err(not_found());\n    }}\n    \
             run().map_err(Error::Run)?;\n    Ok(id)\n}}\n",
            errors_doc(
                "",
                &["[`Error::Run`] if `run` fails."],
                &["[`run`]'s errors, as [`Error::Run`]."]
            )
        );
        assert_eq!(
            checked(&mapped),
            [
                "7:1: [`Error::Run`] is what `send` maps `run`'s errors into, which \"* [`run`]'s \
                 errors, as [`Error::Run`].\" documents under `Forwarded from calls`; remove the \
                 bullet",
                "14:16: `send` returns the error that `not_found` builds, but `Returned directly` \
                 has no bullet for it; add \"* [`Error`] returned from `not_found` if ...\"",
            ]
        );
        let callee_head = format!(
            "/// Sends.\n///\n{}pub fn send(id: u8) -> Result<u8, Error> {{\n    if id == 0 \
             {{\n        Err(errors::closed())?;\n    }}\n    run()?;\n    Ok(id)\n}}\n",
            errors_doc("", &["[`run`] if `run` fails."], &["[`run`]'s errors."])
        );
        assert_eq!(
            checked(&callee_head),
            [
                "7:1: [`run`] names a function rather than an error, and `Forwarded from calls` \
                 documents the errors that `send` forwards from it; remove the bullet",
                "14:9: `send` returns the error that `errors::closed` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`<type>`] returned from \
                 [`errors::closed`] if ...\", with the type that `errors::closed` returns in \
                 place of `<type>`",
            ]
        );
    }

    #[test]
    fn builder_links_are_matched_through_the_files_imports_like_calls() {
        let source_text = |bullet: &str| {
            format!(
                "use crate::errors;\n\n/// Finds.\n///\n/// # Errors\n///\n/// ## Returned \
                 directly\n///\n/// * {bullet}\npub fn find(id: u8) -> Result<u8, Error> {{\n    \
                 if id == 0 {{\n        return Err(errors::not_found(id));\n    }}\n    \
                 Ok(id)\n}}\n"
            )
        };
        for bullet in [
            "[`Error`] returned from [`errors::not_found`] if `id` is zero.",
            "[`Error`] returned from [`crate::errors::not_found`] if `id` is zero.",
        ] {
            assert_eq!(
                checked(&source_text(bullet)),
                Vec::<String>::new(),
                "{bullet}"
            );
        }
        for written in ["other::not_found", "not_found"] {
            assert_eq!(
                checked(&source_text(&format!(
                    "[`Error`] returned from [`{written}`] if `id` is zero."
                ))),
                [format!(
                    "9:1: `find` returns the error that `errors::not_found` builds, but its \
                     bullet says \"returned from [`{written}`]\"; write \"* [`Error`] returned \
                     from [`errors::not_found`] if ...\""
                )]
            );
        }
    }

    #[test]
    fn builder_bullets_take_no_other_builder_than_the_one_they_name() {
        let watch = "/// Starts a watcher.\n///\n/// # Errors\n///\n/// ## Returned \
                     directly\n///\n/// * [`Error`] returned from `on_missing` if the watcher \
                     finds no job.\npub fn watch(is_closed: bool, not_found: impl Fn() -> Error, \
                     on_missing: impl Fn() -> Error + Send + 'static) -> Result<(), Error> {\n    \
                     if is_closed {\n        return Err(not_found());\n    }\n    \
                     tokio::spawn(async move {\n        if poll().is_none() {\n            return \
                     Err(on_missing());\n        }\n        Ok(())\n    });\n    Ok(())\n}\n";
        assert_eq!(
            checked(watch),
            [
                "10:16: `watch` returns the error that `not_found` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`Error`] returned from `not_found` if \
                 ...\""
            ]
        );
        let linked_parameter = "/// Waits.\n///\n/// # Errors\n///\n/// ## Returned \
                                directly\n///\n/// * [`Error`] returned from [`not_found`] if the \
                                job doesn't exist.\npub fn wait(job: Option<u32>, not_found: impl \
                                FnOnce() -> Error) -> Result<u32, Error> {\n    \
                                job.ok_or_else(not_found)\n}\n";
        assert_eq!(
            checked(linked_parameter),
            [
                "7:1: `wait` returns the error that `not_found` builds, but its bullet says \
                 \"returned from [`not_found`]\"; write \"* [`Error`] returned from `not_found` \
                 if ...\""
            ]
        );
    }

    #[test]
    fn a_malformed_old_head_documents_one_builder() {
        let source_text = concat!(
            "/// Finds a job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Status`], as [..], if the job is missing or the store is closed.\n",
            "pub fn find(job: Option<u64>, is_closed: bool) -> Result<u64, Status> {\n",
            "    if is_closed {\n",
            "        return Err(Status::internal(\"closed\"));\n",
            "    }\n",
            "    job.ok_or_else(|| Status::not_found(\"job\"))\n",
            "}\n",
        );
        assert_eq!(
            checked(source_text),
            [
                "7:1: name each `as` target with an intra-doc link, such as \", as \
                 [`Error::Sql`]\"",
                "12:9: `find` returns the error that `Status::not_found` builds, but `Returned \
                 directly` has no bullet for it; add \"* [`Status`] returned from \
                 [`Status::not_found`] if ...\"",
            ]
        );
    }
}
