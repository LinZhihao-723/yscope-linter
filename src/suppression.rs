//! Suppression comments: parsing them, computing the lines they cover, dropping the diagnostics
//! they cover and reporting the ones that covered nothing.
//!
//! A suppression is a plain `//` comment in one of these forms:
//!
//! ```text
//! // yscope-linter: allow(<rule-id>[, <rule-id>]...): <reason>
//! // yscope-linter: allow-item(<rule-id>[, <rule-id>]...): <reason>
//! // yscope-linter: allow-start(<rule-id>[, <rule-id>]...): <reason>
//! // yscope-linter: allow-end(<rule-id>[, <rule-id>]...)
//! // yscope-linter: allow-file(<rule-id>[, <rule-id>]...): <reason>
//! ```
//!
//! Each `<rule-id>` is a [`RuleSelector`]: a rule name, a code, or a set prefix. A rule confirmed
//! per statement, as [`RuleId::is_confirmed_per_statement`] tells, is suppressed only by an `allow`
//! that names it by its name or code and covers one statement.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::fmt;
use std::iter::Peekable;
use std::vec;

use crate::config::RuleSet;
use crate::config::Width;
use crate::diagnostic::Diagnostic;
use crate::diagnostic::DiagnosticKind;
use crate::diagnostic::Position;
use crate::lexer::CommentLine;
use crate::lexer::CommentMarker;
use crate::line_ranges::LineSpan;
use crate::rules::CodeSet;
use crate::rules::InvalidRuleSelector;
use crate::rules::RuleId;
use crate::rules::RuleSelector;
use crate::rules::greedy_wrap;
use crate::syntax::item_lines::ItemLines;
use crate::syntax::statement_lines::StatementLines;

/// One valid suppression, with the lines it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suppression {
    position: Position,
    rule_ids: Vec<RuleId>,
    scope: Scope,
}

impl Suppression {
    /// A suppression covers a diagnostic of a rule it names in these cases:
    ///
    /// * Its scope holds the diagnostic's line.
    /// * It is an `allow`, and the diagnostic belongs to a fn whose header intersects its lines.
    ///
    /// # Returns
    ///
    /// Whether this suppression covers `diagnostic`.
    fn covers(&self, diagnostic: &Diagnostic) -> bool {
        let Some(rule_id) = diagnostic.kind().rule_id() else {
            return false;
        };
        if !self.rule_ids.contains(&rule_id) {
            return false;
        }
        let line = diagnostic.position().line;
        match self.scope {
            Scope::Unit { lines, .. } => {
                lines.contains(line)
                    || diagnostic
                        .fn_header()
                        .is_some_and(|fn_header| fn_header.intersects(lines))
            }
            Scope::Item { lines } => lines.contains(line),
            Scope::Region {
                start_line,
                end_line,
            } => start_line < line && line < end_line,
            Scope::File => true,
        }
    }

    /// # Returns
    ///
    /// The `unused-suppression` diagnostic that reports this suppression.
    fn unused_diagnostic(&self) -> Diagnostic {
        let rule_ids = join_rule_ids(&self.rule_ids);
        let message = match self.scope {
            Scope::Unit { lines, .. } => {
                format!(
                    "this suppression of {rule_ids} covers no finding on {}; remove it",
                    lines.phrase()
                )
            }
            Scope::Item { lines } => format!(
                "this `allow-item` suppression of {rule_ids} covers no finding in its item on {}; \
                 remove it",
                lines.phrase()
            ),
            Scope::Region {
                start_line,
                end_line,
            } => format!(
                "this region suppression of {rule_ids} covers no finding between lines \
                 {start_line} and {end_line}; remove it"
            ),
            Scope::File => format!(
                "this `allow-file` suppression of {rule_ids} covers no finding in the file; \
                 remove it"
            ),
        };
        Diagnostic::new(DiagnosticKind::UnusedSuppression, self.position, message)
    }
}

/// The suppressions of one file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Suppressions {
    suppressions: Vec<Suppression>,

    /// The `allow-item` suppressions whose item isn't located yet.
    unlocated_items: Vec<UnlocatedItem>,
}

impl Suppressions {
    /// # Returns
    ///
    /// Whether some `allow-item` suppression still needs [`Self::locate_items`] or
    /// [`Self::reject_items`].
    pub const fn has_unlocated_items(&self) -> bool {
        !self.unlocated_items.is_empty()
    }

    /// # Returns
    ///
    /// Whether some own-line `allow` suppression has a unit that [`Self::extend_statements`] may
    /// extend: a line that isn't a comment.
    pub fn has_statement_units(&self) -> bool {
        self.suppressions.iter().any(|suppression| {
            matches!(
                suppression.scope,
                Scope::Unit {
                    is_statement_unit: true,
                    ..
                }
            )
        })
    }

    /// # Returns
    ///
    /// Whether some `allow` suppression names a rule confirmed per statement, so
    /// [`Self::reject_header_statement_rules`] needs the file's fn headers.
    pub fn has_statement_rule_units(&self) -> bool {
        self.suppressions.iter().any(|suppression| {
            matches!(suppression.scope, Scope::Unit { .. })
                && suppression
                    .rule_ids
                    .iter()
                    .any(|rule_id| rule_id.is_confirmed_per_statement())
        })
    }

    /// Decides whether an `allow` that names `rule_id` covers `line` by its lines alone, as for a
    /// diagnostic without a fn header. For a rule confirmed per statement, once
    /// [`Self::reject_header_statement_rules`] and [`Self::extend_statements`] have run, this tells
    /// whether a statement-level `allow` confirms a finding at `line`, since no other form can name
    /// the rule.
    ///
    /// # Returns
    ///
    /// Whether such an `allow` covers `line`.
    pub fn confirms(&self, rule_id: RuleId, line: usize) -> bool {
        self.suppressions.iter().any(|suppression| {
            matches!(suppression.scope, Scope::Unit { lines, .. } if lines.contains(line))
                && suppression.rule_ids.contains(&rule_id)
        })
    }

    /// Takes the rules confirmed per statement out of each `allow` suppression in a fn's header,
    /// since such a suppression covers every finding of the fn. A suppression is in a header when
    /// its lines, before [`Self::extend_statements`] extends them, intersect one of `fn_headers`:
    /// an own-line `allow` above a fn or among its attributes and doc lines, or a trailing `allow`
    /// on a header line. A suppression left without rules is dropped.
    ///
    /// Each rule taken out is added to `rejections`, which hold the rejections of the suppressions'
    /// parsing. A rejection there of a rule that only a set of a header suppression names is marked
    /// as in a header, so that its message gives the advice that fits a header.
    pub fn reject_header_statement_rules(
        &mut self,
        fn_headers: &[LineSpan],
        rejections: &mut Vec<StatementRuleRejection>,
    ) {
        for suppression in &mut self.suppressions {
            let Scope::Unit { lines, .. } = suppression.scope else {
                continue;
            };
            if !fn_headers
                .iter()
                .any(|fn_header| fn_header.intersects(lines))
            {
                continue;
            }
            let position = suppression.position;
            for rejection in rejections.iter_mut() {
                if rejection.position == position
                    && let InvalidSuppression::StatementRuleNamedBySet { is_in_header, .. } =
                        &mut rejection.invalid
                {
                    *is_in_header = true;
                }
            }
            suppression.rule_ids.retain(|rule_id| {
                if !rule_id.is_confirmed_per_statement() {
                    return true;
                }
                rejections.push(StatementRuleRejection {
                    rule_id: *rule_id,
                    position,
                    invalid: InvalidSuppression::StatementRuleInHeader { rule_id: *rule_id },
                });
                false
            });
        }
        self.suppressions
            .retain(|suppression| !suppression.rule_ids.is_empty());
    }

    /// Locates the item of each `allow-item` suppression:
    ///
    /// * The suppression's target line is the first line after it that is not an own-line
    ///   suppression comment or a line its reason continues on.
    /// * Its item is the outermost of `item_lines` whose header holds the target line.
    /// * The suppression then covers that item's whole span.
    ///
    /// # Returns
    ///
    /// An `invalid-suppression` diagnostic for each `allow-item` suppression that no item directly
    /// follows.
    pub fn locate_items(&mut self, item_lines: &[ItemLines]) -> Vec<Diagnostic> {
        let mut invalid_suppressions = Vec::new();
        for unlocated_item in std::mem::take(&mut self.unlocated_items) {
            let item = item_lines
                .iter()
                .filter(|item| item.header.contains(unlocated_item.target_line))
                .min_by_key(|item| (item.span.first(), Reverse(item.span.last())));
            match item {
                Some(item) => self.suppressions.push(Suppression {
                    position: unlocated_item.position,
                    rule_ids: unlocated_item.rule_ids,
                    scope: Scope::Item { lines: item.span },
                }),
                None => invalid_suppressions
                    .push(InvalidSuppression::NoItem.into_diagnostic(unlocated_item.position)),
            }
        }
        invalid_suppressions
    }

    /// Drops every `allow-item` suppression, since the file's items can't be located for `reason`.
    ///
    /// # Returns
    ///
    /// An `invalid-suppression` diagnostic for each dropped suppression.
    pub fn reject_items(&mut self, reason: &str) -> Vec<Diagnostic> {
        std::mem::take(&mut self.unlocated_items)
            .into_iter()
            .map(|unlocated_item| {
                InvalidSuppression::ItemNotLocated {
                    reason: reason.to_owned(),
                }
                .into_diagnostic(unlocated_item.position)
            })
            .collect()
    }

    /// Extends each own-line `allow` suppression whose unit is a line that isn't a comment through
    /// the statement on that line:
    ///
    /// * The statements are those of `statement_lines` whose header holds the unit's line, and that
    ///   start at or before the first token of the line in `source_text`. So the line starts with a
    ///   statement, or is among its attributes, and a statement that starts after other code on the
    ///   line, such as one in a fn body opened on the line, doesn't count.
    /// * The unit then runs from that line through the latest last line of these statements.
    ///   Without one, it stays one line.
    ///
    /// # Panics
    ///
    /// Panics if a statement's header holds a line after the statement's last line, which
    /// [`crate::syntax::item_lines::of`] never produces.
    pub fn extend_statements(&mut self, statement_lines: &[StatementLines], source_text: &str) {
        for suppression in &mut self.suppressions {
            let Scope::Unit {
                lines,
                is_statement_unit: true,
            } = &mut suppression.scope
            else {
                continue;
            };
            let target_line = lines.first();
            let Some(first_token) = first_token_position(source_text, target_line) else {
                continue;
            };
            if let Some(last_line) = statement_lines
                .iter()
                .filter(|statement| {
                    statement.lines.header.contains(target_line) && statement.start <= first_token
                })
                .map(|statement| statement.lines.span.last())
                .max()
            {
                *lines = LineSpan::new(target_line, last_line)
                    .expect("a statement ends at or after its header's line");
            }
        }
    }

    /// Drops every diagnostic that a suppression covers, as [`Suppression::covers`] decides, then
    /// reports the suppressions that covered nothing.
    ///
    /// A suppression is reported as unused only when every rule it names is in `rule_set`.
    ///
    /// # Returns
    ///
    /// The diagnostics no suppression covers, followed by an `unused-suppression` diagnostic for
    /// each unused suppression.
    ///
    /// # Panics
    ///
    /// Panics if some `allow-item` suppression is neither located nor rejected.
    pub fn apply(self, diagnostics: Vec<Diagnostic>, rule_set: &RuleSet) -> Vec<Diagnostic> {
        assert!(
            self.unlocated_items.is_empty(),
            "`allow-item` suppressions are located or rejected before they apply"
        );
        let mut used_suppressions: HashSet<usize> = HashSet::new();
        let mut kept: Vec<Diagnostic> = diagnostics
            .into_iter()
            .filter(|diagnostic| {
                let mut is_covered = false;
                for (suppression_index, suppression) in self.suppressions.iter().enumerate() {
                    if suppression.covers(diagnostic) {
                        used_suppressions.insert(suppression_index);
                        is_covered = true;
                    }
                }
                !is_covered
            })
            .collect();
        for (suppression_index, suppression) in self.suppressions.iter().enumerate() {
            if used_suppressions.contains(&suppression_index)
                || !suppression
                    .rule_ids
                    .iter()
                    .all(|rule_id| rule_set.contains(*rule_id))
            {
                continue;
            }
            kept.push(suppression.unused_diagnostic());
        }
        kept
    }
}

/// The comments of one file, split into suppressions and the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedComments {
    pub suppressions: Suppressions,

    /// The comment lines that are neither suppression candidates nor lines that their reasons
    /// continue on, in source order.
    pub comment_lines: Vec<CommentLine>,

    /// An `invalid-suppression` diagnostic for each malformed or misplaced suppression candidate.
    pub invalid_suppressions: Vec<Diagnostic>,

    /// An `unused-suppression` diagnostic for each deprecated rule that a valid suppression names,
    /// since a deprecated rule never reports a finding.
    pub deprecated_rules: Vec<Diagnostic>,

    /// The rejection of each rule confirmed per statement that a form can't name, which the
    /// suppression then leaves out. [`crate::file_context::FileContext::finish`] reports the ones
    /// its run checks as `invalid-suppression` diagnostics.
    pub statement_rule_rejections: Vec<StatementRuleRejection>,
}

impl ParsedComments {
    /// # Returns
    ///
    /// Whether [`Suppressions::reject_header_statement_rules`] needs the file's fn headers: some
    /// `allow` suppression names a rule confirmed per statement, by its name or code or only by a
    /// set.
    pub fn needs_fn_headers(&self) -> bool {
        self.suppressions.has_statement_rule_units()
            || self
                .statement_rule_rejections
                .iter()
                .any(StatementRuleRejection::is_set_rejection_of_allow)
    }
}

/// A rule confirmed per statement that a suppression names in a form that can't confirm it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementRuleRejection {
    pub rule_id: RuleId,

    /// The position of the suppression.
    position: Position,

    /// Why the suppression can't name the rule.
    invalid: InvalidSuppression,
}

impl StatementRuleRejection {
    pub const fn position(&self) -> Position {
        self.position
    }

    /// # Returns
    ///
    /// The `invalid-suppression` diagnostic that reports the suppression for the rule.
    pub fn into_diagnostic(self) -> Diagnostic {
        self.invalid.into_diagnostic(self.position)
    }

    /// # Returns
    ///
    /// Whether the suppression is an `allow` or an `allow-item`, which covers at most one item.
    pub const fn is_item_scoped(&self) -> bool {
        matches!(
            self.invalid,
            InvalidSuppression::StatementRuleInHeader { .. }
                | InvalidSuppression::StatementRuleNamedBySet {
                    kind: SuppressionKind::Allow | SuppressionKind::AllowItem,
                    ..
                }
                | InvalidSuppression::StatementRuleInBroadForm {
                    kind: SuppressionKind::Allow | SuppressionKind::AllowItem,
                    ..
                }
        )
    }

    /// # Returns
    ///
    /// Whether only a set of an `allow` suppression names the rule.
    const fn is_set_rejection_of_allow(&self) -> bool {
        matches!(
            self.invalid,
            InvalidSuppression::StatementRuleNamedBySet {
                kind: SuppressionKind::Allow,
                ..
            }
        )
    }
}

/// Splits a file's comment lines into suppressions and the rest.
///
/// A suppression candidate is a plain `//` comment whose trimmed text starts with `yscope-linter:`.
/// The reason of an own-line candidate that parses with a reason continues on the next line of its
/// comment block while that line isn't empty or a candidate, and the line above it is full at
/// `width`, as [`greedy_wrap::is_full`] decides. The reason ends at the first line that doesn't
/// continue it, and its lines belong to the candidate.
///
/// The lines a valid suppression covers depend on its form:
///
/// * `allow`, trailing (with code before it): its own line.
/// * `allow`, own-line: the next unit, which starts at the first following line that is not an
///   own-line suppression candidate or a line its reason continues on:
///   * If that line is an own-line comment, the unit is the whole comment block starting there.
///   * Otherwise, the unit is that single line, which [`Suppressions::extend_statements`] extends
///     through the statement on it.
/// * `allow-item`: the item it directly precedes, once [`Suppressions::locate_items`] finds it. A
///   trailing one is invalid.
/// * `allow-start` and `allow-end`: for each rule, the lines strictly between an `allow-start` and
///   the next `allow-end` that names the rule. A start without an end, an end without an open
///   start, and a start for a rule whose region is still open are invalid.
/// * `allow-file`: the whole file. One after `header_end`, the end of the file header, is invalid.
///
/// A deprecated rule that a valid suppression names is reported and covers nothing, so a
/// suppression that names only deprecated rules covers no lines. So does a rule confirmed per
/// statement that only a set names, or that a form other than `allow` names: each is a statement
/// rule rejection.
///
/// # Returns
///
/// The suppressions, the comment lines that are neither candidates nor reason continuations, the
/// diagnostics of invalid candidates, the diagnostics of the deprecated rules that valid
/// suppressions name, and the statement rule rejections.
///
/// # Panics
///
/// Panics if a covered unit ends before it starts, which [`CommentLine::continues_block`] rules
/// out.
pub fn parse(
    comment_lines: Vec<CommentLine>,
    header_end: Option<Position>,
    width: Width,
) -> ParsedComments {
    let (candidates, remaining_comment_lines) = split_candidates(comment_lines, width);
    let own_line_candidate_lines: Vec<usize> = candidates
        .iter()
        .filter(|candidate| candidate.comment_line.is_own_line)
        .flat_map(|candidate| candidate.comment_line.line..=candidate.last_line)
        .collect();
    let own_line_comment_indices: BTreeMap<usize, usize> = remaining_comment_lines
        .iter()
        .enumerate()
        .filter(|(_, comment_line)| comment_line.is_own_line)
        .map(|(index, comment_line)| (comment_line.line, index))
        .collect();
    let next_unit_start = |line: usize| {
        let mut first = line + 1;
        while own_line_candidate_lines.binary_search(&first).is_ok() {
            first += 1;
        }
        first
    };

    let mut parser = Parser::default();
    for Candidate {
        comment_line,
        directive,
        ..
    } in candidates
    {
        let position = Position {
            line: comment_line.line,
            column: comment_line.marker_column,
        };
        let Directive {
            kind,
            rule_ids,
            deprecated_rule_ids,
            set_only_statement_rules,
            ..
        } = match directive {
            Ok(directive) => directive,
            Err(invalid) => {
                parser.reject(invalid, position);
                continue;
            }
        };
        if let Some(invalid) = kind.misplacement(comment_line.is_own_line, position, header_end) {
            parser.reject(invalid, position);
            continue;
        }
        parser.deprecated_rules.extend(
            deprecated_rule_ids
                .into_iter()
                .map(|rule_id| deprecated_rule_diagnostic(rule_id, position)),
        );
        let rule_ids =
            parser.reject_statement_rules(kind, rule_ids, &set_only_statement_rules, position);
        if rule_ids.is_empty() {
            continue;
        }
        match kind {
            SuppressionKind::Allow => {
                let scope = if comment_line.is_own_line {
                    let first = next_unit_start(comment_line.line);
                    let block_last = own_line_comment_indices
                        .get(&first)
                        .map(|index| block_last_line(&remaining_comment_lines, *index));
                    Scope::Unit {
                        lines: LineSpan::new(first, block_last.unwrap_or(first)).expect(
                            "a covered unit starts after line 0 and ends at or after its start",
                        ),
                        is_statement_unit: block_last.is_none(),
                    }
                } else {
                    Scope::Unit {
                        lines: LineSpan::single(comment_line.line),
                        is_statement_unit: false,
                    }
                };
                parser.suppressions.push(Suppression {
                    position,
                    rule_ids,
                    scope,
                });
            }
            SuppressionKind::AllowItem => {
                parser.unlocated_items.push(UnlocatedItem {
                    position,
                    rule_ids,
                    target_line: next_unit_start(comment_line.line),
                });
            }
            SuppressionKind::AllowStart => parser.open_regions(position, rule_ids),
            SuppressionKind::AllowEnd => parser.close_regions(position, rule_ids),
            SuppressionKind::AllowFile => parser.suppressions.push(Suppression {
                position,
                rule_ids,
                scope: Scope::File,
            }),
        }
    }
    parser.finish(remaining_comment_lines)
}

/// The prefix that makes a plain comment a suppression candidate.
const SUPPRESSION_PREFIX: &str = "yscope-linter:";

/// The lines a suppression covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// An `allow`: its lines, and the findings of the fns whose header intersects them.
    Unit {
        lines: LineSpan,

        /// Whether the `allow` is own-line and `lines` is the single line after it, which isn't a
        /// comment, so [`Suppressions::extend_statements`] extends it through the statement there.
        is_statement_unit: bool,
    },

    /// An `allow-item`: the lines of its item.
    Item { lines: LineSpan },

    /// An `allow-start` and its `allow-end`: the lines strictly between them.
    Region { start_line: usize, end_line: usize },

    /// An `allow-file`: the whole file.
    File,
}

/// An `allow-item` suppression whose item isn't located yet.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnlocatedItem {
    position: Position,
    rule_ids: Vec<RuleId>,

    /// The first line after the suppression that isn't an own-line suppression candidate or a line
    /// that a reason continues on.
    target_line: usize,
}

/// The form of a suppression, named by the keyword after the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuppressionKind {
    Allow,
    AllowItem,
    AllowStart,
    AllowEnd,
    AllowFile,
}

impl SuppressionKind {
    const ALL: [Self; 5] = [
        Self::Allow,
        Self::AllowItem,
        Self::AllowStart,
        Self::AllowEnd,
        Self::AllowFile,
    ];

    /// # Returns
    ///
    /// The form with the keyword `keyword`, or [`None`] if no form has it.
    fn from_keyword(keyword: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.keyword() == keyword)
    }

    /// # Returns
    ///
    /// The keyword that names the form after the prefix.
    const fn keyword(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::AllowItem => "allow-item",
            Self::AllowStart => "allow-start",
            Self::AllowEnd => "allow-end",
            Self::AllowFile => "allow-file",
        }
    }

    /// # Returns
    ///
    /// Why a suppression of this form at `position` is misplaced: an `allow-item` that isn't on its
    /// own line, or an `allow-file` after `header_end`. [`None`] if it isn't misplaced.
    fn misplacement(
        self,
        is_own_line: bool,
        position: Position,
        header_end: Option<Position>,
    ) -> Option<InvalidSuppression> {
        match self {
            Self::AllowItem if !is_own_line => Some(InvalidSuppression::TrailingItem),
            Self::AllowFile if header_end.is_some_and(|header_end| position > header_end) => {
                Some(InvalidSuppression::MisplacedFile)
            }
            Self::Allow | Self::AllowItem | Self::AllowStart | Self::AllowEnd | Self::AllowFile => {
                None
            }
        }
    }

    /// # Returns
    ///
    /// Whether the form needs a reason, which every form but `allow-end` does.
    const fn needs_reason(self) -> bool {
        !matches!(self, Self::AllowEnd)
    }

    /// # Returns
    ///
    /// The syntax of the form, as a code span for messages.
    fn syntax(self) -> String {
        let reason = if self.needs_reason() {
            ": <reason>"
        } else {
            ""
        };
        format!(
            "`// {SUPPRESSION_PREFIX} {}(<rule-id>[, <rule-id>]...){reason}`",
            self.keyword()
        )
    }
}

/// The parsed text of a suppression candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Directive {
    kind: SuppressionKind,

    /// The rules the suppression names that aren't deprecated, without duplicates.
    rule_ids: Vec<RuleId>,

    /// The deprecated rules the suppression names by name or code, without duplicates.
    deprecated_rule_ids: Vec<RuleId>,

    /// The rules confirmed per statement that only a set of the suppression names. They aren't in
    /// `rule_ids`.
    set_only_statement_rules: Vec<SetOnlyRule>,

    /// Whether a non-blank reason follows `):`.
    has_reason: bool,
}

impl Directive {
    /// Parses the text of a suppression candidate: the prefix, the keyword of a form, the `(...)`
    /// list of [`RuleSelector`]s, and `: <reason>`, which only `allow-end` may leave out.
    ///
    /// # Returns
    ///
    /// The directive on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`InvalidSuppression::Syntax`] if the text doesn't have the form's syntax.
    /// * [`InvalidSuppression::UnknownKind`] if the keyword names no form.
    /// * [`InvalidSuppression::NoRuleIds`] if the `(...)` list is empty.
    /// * [`InvalidSuppression::MissingReason`] if the form needs a reason and the reason is empty.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`str::parse`]'s errors, as [`InvalidSuppression::Selector`], when the list names a meta
    ///   diagnostic or an unknown rule.
    fn parse(text: &str) -> Result<Self, InvalidSuppression> {
        let directive = text
            .trim_start()
            .strip_prefix(SUPPRESSION_PREFIX)
            .ok_or(InvalidSuppression::Syntax {
                kind: SuppressionKind::Allow,
            })?
            .trim_start();
        let keyword_end = directive
            .find(|character: char| !(character.is_alphanumeric() || "-_".contains(character)))
            .unwrap_or(directive.len());
        let (keyword, arguments) = directive.split_at(keyword_end);
        if keyword.is_empty() {
            return Err(InvalidSuppression::Syntax {
                kind: SuppressionKind::Allow,
            });
        }
        let kind = SuppressionKind::from_keyword(keyword).ok_or_else(|| {
            InvalidSuppression::UnknownKind {
                keyword: keyword.to_owned(),
            }
        })?;
        let syntax_error = InvalidSuppression::Syntax { kind };
        let (id_list, rest) = arguments
            .strip_prefix('(')
            .and_then(|arguments| arguments.split_once(')'))
            .ok_or_else(|| syntax_error.clone())?;
        let reason = match rest.trim_start().strip_prefix(':') {
            Some(reason) => Some(reason),
            None if !kind.needs_reason() && rest.trim().is_empty() => None,
            None => return Err(syntax_error),
        };

        let mut rule_ids = Vec::new();
        let mut deprecated_rule_ids = Vec::new();
        let mut named_rule_ids = Vec::new();
        let mut set_only_statement_rules: Vec<SetOnlyRule> = Vec::new();
        for id in id_list.split(',').map(str::trim) {
            if id.is_empty() {
                return Err(if id_list.trim().is_empty() {
                    InvalidSuppression::NoRuleIds { kind }
                } else {
                    syntax_error
                });
            }
            let selector = id
                .parse::<RuleSelector>()
                .map_err(|error| InvalidSuppression::Selector { error })?;
            match selector {
                RuleSelector::Rule(rule_id) => named_rule_ids.push(rule_id),
                RuleSelector::Set(set) => {
                    for rule_id in selector.rule_ids() {
                        if rule_id.is_confirmed_per_statement()
                            && !set_only_statement_rules
                                .iter()
                                .any(|set_only_rule| set_only_rule.rule_id == rule_id)
                        {
                            set_only_statement_rules.push(SetOnlyRule { rule_id, set });
                        }
                    }
                }
            }
            for rule_id in selector.rule_ids() {
                let target = if rule_id.is_deprecated() {
                    &mut deprecated_rule_ids
                } else {
                    &mut rule_ids
                };
                if !target.contains(&rule_id) {
                    target.push(rule_id);
                }
            }
        }
        if kind.needs_reason() && reason.is_none_or(|reason| reason.trim().is_empty()) {
            return Err(InvalidSuppression::MissingReason { kind });
        }
        set_only_statement_rules
            .retain(|set_only_rule| !named_rule_ids.contains(&set_only_rule.rule_id));
        rule_ids.retain(|rule_id| {
            !set_only_statement_rules
                .iter()
                .any(|set_only_rule| set_only_rule.rule_id == *rule_id)
        });
        Ok(Self {
            kind,
            rule_ids,
            deprecated_rule_ids,
            set_only_statement_rules,
            has_reason: reason.is_some_and(|reason| !reason.trim().is_empty()),
        })
    }
}

/// A rule confirmed per statement that only a set of a suppression names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SetOnlyRule {
    rule_id: RuleId,
    set: CodeSet,
}

/// Why a suppression candidate is invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InvalidSuppression {
    /// The text after the keyword doesn't have the `(...)` list and reason of form `kind`, or there
    /// is no keyword.
    Syntax { kind: SuppressionKind },

    /// The keyword after the prefix names no form.
    UnknownKind { keyword: String },

    /// The `(...)` list is empty.
    NoRuleIds { kind: SuppressionKind },

    /// An ID in the `(...)` list names a meta diagnostic, which can't be suppressed, or no rule.
    Selector { error: InvalidRuleSelector },

    /// The reason after `):` is empty, and form `kind` needs one.
    MissingReason { kind: SuppressionKind },

    /// An `allow-item` follows code on its line.
    TrailingItem,

    /// No item directly follows an `allow-item`.
    NoItem,

    /// The items of the file can't be located for `reason`, so no `allow-item` can be resolved.
    ItemNotLocated { reason: String },

    /// An `allow-start` names a rule whose region, opened on `open_line`, is still open.
    NestedRegion { rule_id: RuleId, open_line: usize },

    /// An `allow-end` names rules that have no open region.
    UnopenedRegion { rule_ids: Vec<RuleId> },

    /// An `allow-start` opens regions for rules that no `allow-end` closes.
    UnclosedRegion { rule_ids: Vec<RuleId> },

    /// An `allow-file` comes after the file header.
    MisplacedFile,

    /// Only the set `set` of a suppression of form `kind` names `rule_id`, which is confirmed per
    /// statement. `is_in_header` tells whether the suppression is an `allow` in a fn's header.
    StatementRuleNamedBySet {
        rule_id: RuleId,
        set: CodeSet,
        kind: SuppressionKind,
        is_in_header: bool,
    },

    /// A suppression of form `kind`, other than `allow`, names `rule_id`, which is confirmed per
    /// statement.
    StatementRuleInBroadForm {
        rule_id: RuleId,
        kind: SuppressionKind,
    },

    /// An `allow` in a fn's header names `rule_id`, which is confirmed per statement.
    StatementRuleInHeader { rule_id: RuleId },
}

impl InvalidSuppression {
    /// # Returns
    ///
    /// The `invalid-suppression` diagnostic at `position` that reports this problem.
    fn into_diagnostic(self, position: Position) -> Diagnostic {
        Diagnostic::new(
            DiagnosticKind::InvalidSuppression,
            position,
            self.to_string(),
        )
    }
}

impl fmt::Display for InvalidSuppression {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        const ITEM_PLACEMENT: &str = "put it on its own line directly above an item, or among the \
                                      item's attributes and doc comments";
        match self {
            Self::Syntax { kind } => {
                write!(
                    formatter,
                    "malformed suppression; expected {}",
                    kind.syntax()
                )
            }
            Self::UnknownKind { keyword } => {
                let keywords: Vec<_> = SuppressionKind::ALL
                    .iter()
                    .map(|kind| format!("`{}`", kind.keyword()))
                    .collect();
                write!(
                    formatter,
                    "unknown suppression form `{keyword}`; expected one of {}",
                    keywords.join(", ")
                )
            }
            Self::NoRuleIds { kind } => write!(
                formatter,
                "suppression names no rule; expected {}",
                kind.syntax()
            ),
            Self::Selector {
                error: InvalidRuleSelector::Meta { text },
            } => {
                write!(formatter, "`{text}` is not a rule and can't be suppressed")
            }
            Self::Selector { error } => write!(formatter, "{error}"),
            Self::MissingReason { kind } => write!(
                formatter,
                "suppression needs a reason after `):`; expected {}",
                kind.syntax()
            ),
            Self::TrailingItem => write!(
                formatter,
                "an `allow-item` suppression can't follow code on its line; {ITEM_PLACEMENT}"
            ),
            Self::NoItem => write!(
                formatter,
                "no item directly follows this `allow-item` suppression; {ITEM_PLACEMENT}"
            ),
            Self::ItemNotLocated { reason } => write!(
                formatter,
                "can't locate the item of this `allow-item` suppression: {reason}"
            ),
            Self::NestedRegion { rule_id, open_line } => write!(
                formatter,
                "`{rule_id}` already has a region open from line {open_line}; end it with \
                 `allow-end` first"
            ),
            Self::UnopenedRegion { rule_ids } => write!(
                formatter,
                "this `allow-end` of {} closes no open region; open it with `allow-start` first",
                join_rule_ids(rule_ids)
            ),
            Self::UnclosedRegion { rule_ids } => write!(
                formatter,
                "this `allow-start` of {} has no matching `allow-end`; close it with `// \
                 {SUPPRESSION_PREFIX} allow-end({})`",
                join_rule_ids(rule_ids),
                join_rule_ids(rule_ids)
            ),
            Self::MisplacedFile => write!(
                formatter,
                "an `allow-file` suppression must be in the file header, before the first item \
                 and its attributes and doc comments"
            ),
            Self::StatementRuleNamedBySet {
                rule_id,
                set,
                kind,
                is_in_header,
            } => write!(
                formatter,
                "the set `{}` doesn't name `{rule_id}` ({}), whose sites are confirmed one \
                 statement at a time{}",
                set.prefix(),
                rule_id.code(),
                set_rejection_advice(*rule_id, *set, *kind, *is_in_header)
            ),
            Self::StatementRuleInBroadForm { rule_id, kind } => write!(
                formatter,
                "`{}` can't confirm `{rule_id}` ({}) sites, which are confirmed one statement at \
                 a time; {}",
                kind.keyword(),
                rule_id.code(),
                statement_placement(*rule_id)
            ),
            Self::StatementRuleInHeader { rule_id } => write!(
                formatter,
                "an `allow` in a fn's header can't confirm `{rule_id}` ({}) sites, which are \
                 confirmed one statement at a time; {}, splitting a one-line fn first",
                rule_id.code(),
                statement_placement(*rule_id)
            ),
        }
    }
}

/// The state of parsing one file's suppression candidates in source order.
#[derive(Debug, Default)]
struct Parser {
    suppressions: Vec<Suppression>,
    unlocated_items: Vec<UnlocatedItem>,
    invalid_suppressions: Vec<Diagnostic>,
    deprecated_rules: Vec<Diagnostic>,
    statement_rule_rejections: Vec<StatementRuleRejection>,

    /// The regions that are open, in the order they opened.
    open_regions: Vec<OpenRegion>,
}

impl Parser {
    /// Records an invalid suppression candidate at `position`.
    fn reject(&mut self, invalid: InvalidSuppression, position: Position) {
        self.invalid_suppressions
            .push(invalid.into_diagnostic(position));
    }

    /// Rejects the rules confirmed per statement that the suppression of form `kind` at `position`
    /// can't name: each of `set_only_rules`, and each of `rule_ids` unless `kind` is `allow`.
    ///
    /// # Returns
    ///
    /// The rules of `rule_ids` that the suppression keeps.
    fn reject_statement_rules(
        &mut self,
        kind: SuppressionKind,
        mut rule_ids: Vec<RuleId>,
        set_only_rules: &[SetOnlyRule],
        position: Position,
    ) -> Vec<RuleId> {
        for set_only_rule in set_only_rules {
            self.reject_statement_rule(
                set_only_rule.rule_id,
                InvalidSuppression::StatementRuleNamedBySet {
                    rule_id: set_only_rule.rule_id,
                    set: set_only_rule.set,
                    kind,
                    is_in_header: false,
                },
                position,
            );
        }
        if kind != SuppressionKind::Allow {
            rule_ids.retain(|rule_id| {
                if !rule_id.is_confirmed_per_statement() {
                    return true;
                }
                self.reject_statement_rule(
                    *rule_id,
                    InvalidSuppression::StatementRuleInBroadForm {
                        rule_id: *rule_id,
                        kind,
                    },
                    position,
                );
                false
            });
        }
        rule_ids
    }

    /// Records that the suppression at `position` can't name `rule_id`, a rule confirmed per
    /// statement, for the reason `invalid`.
    fn reject_statement_rule(
        &mut self,
        rule_id: RuleId,
        invalid: InvalidSuppression,
        position: Position,
    ) {
        self.statement_rule_rejections.push(StatementRuleRejection {
            rule_id,
            position,
            invalid,
        });
    }

    /// Opens a region at the `allow-start` at `start` for each of `rule_ids`. A rule whose region
    /// is already open keeps that region, and gets an invalid suppression at `start`.
    fn open_regions(&mut self, start: Position, rule_ids: Vec<RuleId>) {
        for rule_id in rule_ids {
            match self
                .open_regions
                .iter()
                .find(|open_region| open_region.rule_id == rule_id)
            {
                Some(open_region) => {
                    let open_line = open_region.start.line;
                    self.reject(
                        InvalidSuppression::NestedRegion { rule_id, open_line },
                        start,
                    );
                }
                None => self.open_regions.push(OpenRegion { rule_id, start }),
            }
        }
    }

    /// Closes the open region of each of `rule_ids` at the `allow-end` at `end`:
    ///
    /// * The regions that opened at the same `allow-start` become one suppression, at that start.
    /// * The rules without an open region get one invalid suppression at `end`.
    fn close_regions(&mut self, end: Position, rule_ids: Vec<RuleId>) {
        let mut closed: Vec<Suppression> = Vec::new();
        let mut unopened = Vec::new();
        for rule_id in rule_ids {
            let Some(index) = self
                .open_regions
                .iter()
                .position(|open_region| open_region.rule_id == rule_id)
            else {
                unopened.push(rule_id);
                continue;
            };
            let start = self.open_regions.remove(index).start;
            match closed
                .iter_mut()
                .find(|suppression| suppression.position == start)
            {
                Some(suppression) => suppression.rule_ids.push(rule_id),
                None => closed.push(Suppression {
                    position: start,
                    rule_ids: vec![rule_id],
                    scope: Scope::Region {
                        start_line: start.line,
                        end_line: end.line,
                    },
                }),
            }
        }
        self.suppressions.extend(closed);
        if !unopened.is_empty() {
            self.reject(
                InvalidSuppression::UnopenedRegion { rule_ids: unopened },
                end,
            );
        }
    }

    /// Reports the regions left open, one invalid suppression per `allow-start`.
    ///
    /// # Returns
    ///
    /// The parsed comments, with `comment_lines` as the comment lines that are neither suppression
    /// candidates nor lines that their reasons continue on.
    fn finish(mut self, comment_lines: Vec<CommentLine>) -> ParsedComments {
        let mut unclosed: BTreeMap<Position, Vec<RuleId>> = BTreeMap::new();
        for open_region in std::mem::take(&mut self.open_regions) {
            unclosed
                .entry(open_region.start)
                .or_default()
                .push(open_region.rule_id);
        }
        for (start, rule_ids) in unclosed {
            self.reject(InvalidSuppression::UnclosedRegion { rule_ids }, start);
        }
        ParsedComments {
            suppressions: Suppressions {
                suppressions: self.suppressions,
                unlocated_items: self.unlocated_items,
            },
            comment_lines,
            invalid_suppressions: self.invalid_suppressions,
            deprecated_rules: self.deprecated_rules,
            statement_rule_rejections: self.statement_rule_rejections,
        }
    }
}

/// A region that an `allow-start` opened for one rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenRegion {
    rule_id: RuleId,
    start: Position,
}

/// A suppression candidate, with its parsed text.
#[derive(Debug)]
struct Candidate {
    comment_line: CommentLine,
    directive: Result<Directive, InvalidSuppression>,

    /// The candidate's own line, or the last line its reason continues on.
    last_line: usize,
}

impl Candidate {
    /// Factory function.
    ///
    /// Parses the text of the suppression candidate `comment_line`. If it is an own-line candidate
    /// that parses with a reason, the lines its reason continues on at `width`, as
    /// [`is_reason_continuation`] decides, are taken from the front of `following_lines`.
    ///
    /// # Returns
    ///
    /// The candidate.
    fn new(
        comment_line: CommentLine,
        following_lines: &mut Peekable<vec::IntoIter<CommentLine>>,
        width: Width,
    ) -> Self {
        let directive = Directive::parse(&comment_line.text);
        let mut last_line = comment_line.line;
        if directive
            .as_ref()
            .is_ok_and(|directive| directive.has_reason)
        {
            let mut previous: Option<CommentLine> = None;
            while let Some(continuation) = following_lines.next_if(|next| {
                is_reason_continuation(next, previous.as_ref().unwrap_or(&comment_line), width)
            }) {
                last_line = continuation.line;
                previous = Some(continuation);
            }
        }
        Self {
            comment_line,
            directive,
            last_line,
        }
    }
}

/// # Returns
///
/// Whether `comment_line` is a suppression candidate: a plain comment whose trimmed text starts
/// with `yscope-linter:`.
fn is_candidate(comment_line: &CommentLine) -> bool {
    comment_line.marker == CommentMarker::Plain
        && comment_line
            .text
            .trim_start()
            .starts_with(SUPPRESSION_PREFIX)
}

/// Splits `comment_lines` into the suppression candidates, each with the lines that its reason
/// continues on at `width`, and the other comment lines.
///
/// # Returns
///
/// A tuple containing:
///
/// * The candidates, in source order.
/// * The comment lines that are neither candidates nor lines that their reasons continue on, in
///   source order.
fn split_candidates(
    comment_lines: Vec<CommentLine>,
    width: Width,
) -> (Vec<Candidate>, Vec<CommentLine>) {
    let mut candidates = Vec::new();
    let mut remaining_comment_lines = Vec::new();
    let mut comment_lines = comment_lines.into_iter().peekable();
    while let Some(comment_line) = comment_lines.next() {
        if is_candidate(&comment_line) {
            candidates.push(Candidate::new(comment_line, &mut comment_lines, width));
        } else {
            remaining_comment_lines.push(comment_line);
        }
    }
    (candidates, remaining_comment_lines)
}

/// # Returns
///
/// Whether the reason of an own-line suppression candidate continues on `comment_line`, which
/// follows `previous`, the candidate or the last line its reason continues on so far. It does when
/// `comment_line` continues their comment block, isn't empty or a candidate, and `previous` is full
/// before it at `width`, as [`greedy_wrap::is_full`] decides.
fn is_reason_continuation(
    comment_line: &CommentLine,
    previous: &CommentLine,
    width: Width,
) -> bool {
    comment_line.continues_block(previous)
        && !is_candidate(comment_line)
        && !comment_line.text.trim().is_empty()
        && greedy_wrap::is_full(previous, comment_line, width)
}

/// # Returns
///
/// The position of the first token on the 1-based line `line` of `source_text`, or [`None`] if the
/// line is blank or past the end of the text.
fn first_token_position(source_text: &str, line: usize) -> Option<Position> {
    let text = source_text.lines().nth(line - 1)?;
    let indent = text
        .chars()
        .take_while(|character| character.is_whitespace())
        .count();
    (indent < text.chars().count()).then_some(Position {
        line,
        column: indent + 1,
    })
}

/// # Returns
///
/// The last line of the comment block that starts at `comment_lines[start_index]`.
fn block_last_line(comment_lines: &[CommentLine], start_index: usize) -> usize {
    let mut last_index = start_index;
    while let Some(next) = comment_lines.get(last_index + 1)
        && next.continues_block(&comment_lines[last_index])
    {
        last_index += 1;
    }
    comment_lines[last_index].line
}

/// # Returns
///
/// The `unused-suppression` diagnostic at `position` that reports the deprecated rule `rule_id`.
fn deprecated_rule_diagnostic(rule_id: RuleId, position: Position) -> Diagnostic {
    Diagnostic::new(
        DiagnosticKind::UnusedSuppression,
        position,
        format!(
            "`{rule_id}` ({}) is deprecated and never reports a finding; remove it from this \
             suppression",
            rule_id.code()
        ),
    )
}

/// # Returns
///
/// `rule_ids` joined with `, `.
fn join_rule_ids(rule_ids: &[RuleId]) -> String {
    rule_ids
        .iter()
        .map(|rule_id| rule_id.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// # Returns
///
/// The advice that ends the message of a rejection of `rule_id`, a rule confirmed per statement
/// that only the set `set` of a suppression of form `kind` names:
///
/// * For an `allow` outside a fn's header, to name the rule by its name or code.
/// * For any other form, or for an `allow` in a fn's header as `is_in_header` tells, which can't
///   name the rule either, to name the set's other rules instead and confirm each site on its
///   statement.
fn set_rejection_advice(
    rule_id: RuleId,
    set: CodeSet,
    kind: SuppressionKind,
    is_in_header: bool,
) -> String {
    if kind == SuppressionKind::Allow && !is_in_header {
        return "; name it by its name or code".to_owned();
    }
    let form = if is_in_header {
        "an `allow` in a fn's header".to_owned()
    } else {
        format!("`{}`", kind.keyword())
    };
    let mut other_codes: Vec<String> = RuleSelector::Set(set)
        .rule_ids()
        .filter(|other| !other.is_confirmed_per_statement())
        .map(|other| format!("`{}`", other.code()))
        .collect();
    other_codes.sort();
    format!(
        ", which {form} can't do; name the set's other rules instead ({}), and for each site, {}",
        other_codes.join(", "),
        statement_placement(rule_id)
    )
}

/// # Returns
///
/// The advice on where to put a suppression that confirms a site of `rule_id`, a rule confirmed per
/// statement.
fn statement_placement(rule_id: RuleId) -> String {
    format!(
        "put `// {SUPPRESSION_PREFIX} allow({rule_id}): <reason>` on its own line above the \
         statement, or at the end of the line of the site"
    )
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use super::*;
    use crate::lexer;
    use crate::syntax::item_lines;
    use crate::syntax::statement_lines;

    const ALLOW_ERRORS_DOC: &str = "// yscope-linter: allow(errors-doc): reason\n";
    const ITEM_ERRORS_DOC: &str = "// yscope-linter: allow-item(errors-doc): reason\n";
    const START_ERRORS_DOC: &str = "// yscope-linter: allow-start(errors-doc): reason\n";
    const END_ERRORS_DOC: &str = "// yscope-linter: allow-end(errors-doc)\n";
    const FILE_ERRORS_DOC: &str = "// yscope-linter: allow-file(errors-doc): reason\n";

    /// Parses the suppressions of `source_text` as [`parse_source_at`] does, at the default width.
    fn parse_source(source_text: &str) -> ParsedComments {
        parse_source_at(source_text, Width::DEFAULT)
    }

    /// Parses the suppressions of `source_text` at `width`, locates the items of its `allow-item`
    /// suppressions in its syntax tree, and extends its own-line `allow` suppressions through the
    /// statements they precede if it parses.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't lex, or has an `allow-item` suppression and doesn't parse.
    fn parse_source_at(source_text: &str, width: Width) -> ParsedComments {
        let lexed = lexer::lex(source_text);
        assert_eq!(lexed.error, None);
        let mut parsed = parse(lexed.comment_lines, lexed.header_end, width);
        if parsed.suppressions.has_unlocated_items() {
            let syntax_tree = syn::parse_file(source_text).expect("valid file");
            let invalid = parsed
                .suppressions
                .locate_items(&item_lines::collect(&syntax_tree));
            parsed.invalid_suppressions.extend(invalid);
        }
        if parsed.suppressions.has_statement_units()
            && let Ok(syntax_tree) = syn::parse_file(source_text)
        {
            parsed
                .suppressions
                .extend_statements(&statement_lines::collect(&syntax_tree), source_text);
        }
        parsed
    }

    /// # Returns
    ///
    /// The lines of the comment lines of `source_text` that aren't suppressions or reason
    /// continuations.
    fn remaining_lines(source_text: &str) -> Vec<usize> {
        parse_source(source_text)
            .comment_lines
            .iter()
            .map(|comment_line| comment_line.line)
            .collect()
    }

    fn rule_ids(text: &str) -> Result<Vec<RuleId>, InvalidSuppression> {
        Directive::parse(text).map(|directive| directive.rule_ids)
    }

    fn covered_spans(parsed: &ParsedComments) -> Vec<String> {
        parsed
            .suppressions
            .suppressions
            .iter()
            .map(|suppression| match suppression.scope {
                Scope::Unit { lines, .. } | Scope::Item { lines } => lines.to_string(),
                Scope::Region {
                    start_line,
                    end_line,
                } => format!("({start_line}, {end_line})"),
                Scope::File => "file".to_owned(),
            })
            .collect()
    }

    /// # Returns
    ///
    /// The `(line, message)` of each invalid suppression of `source_text`.
    fn invalid(source_text: &str) -> Vec<(usize, String)> {
        let mut invalid: Vec<_> = parse_source(source_text)
            .invalid_suppressions
            .iter()
            .map(|diagnostic| (diagnostic.position().line, diagnostic.message().to_owned()))
            .collect();
        invalid.sort();
        invalid
    }

    /// # Returns
    ///
    /// The lines among the first `num_lines` whose `rule_id` finding the suppressions of
    /// `source_text` cover.
    fn covered_lines(source_text: &str, rule_id: RuleId, num_lines: usize) -> Vec<usize> {
        let suppressions = parse_source(source_text).suppressions;
        (1..=num_lines)
            .filter(|line| {
                suppressions
                    .suppressions
                    .iter()
                    .any(|suppression| suppression.covers(&finding(rule_id, *line)))
            })
            .collect()
    }

    /// # Returns
    ///
    /// The messages of the unused suppressions of `source_text` when nothing is found.
    fn unused_messages(source_text: &str) -> Vec<String> {
        parse_source(source_text)
            .suppressions
            .apply(Vec::new(), &RuleSet::all())
            .iter()
            .map(|diagnostic| diagnostic.message().to_owned())
            .collect()
    }

    /// # Returns
    ///
    /// The line `prefix` padded with `a`s to `columns` columns, with a line break.
    fn padded(prefix: &str, columns: usize) -> String {
        format!("{prefix}{}\n", "a".repeat(columns - prefix.chars().count()))
    }

    fn finding(rule_id: RuleId, line: usize) -> Diagnostic {
        Diagnostic::new(
            rule_id.into(),
            Position { line, column: 1 },
            "finding".to_owned(),
        )
    }

    #[test]
    fn valid_suppressions_parse_their_rule_ids() {
        assert_eq!(
            rule_ids(" yscope-linter: allow(errors-doc, comment-greedy-wrap, errors-doc): why"),
            Ok(vec![RuleId::ErrorsDoc, RuleId::CommentGreedyWrap])
        );
        assert_eq!(
            rule_ids("yscope-linter:allow( errors-doc ):reason"),
            Ok(vec![RuleId::ErrorsDoc])
        );
    }

    #[test]
    fn suppressions_name_rules_by_name_code_or_set() {
        assert_eq!(
            rule_ids(" yscope-linter: allow(DOC002, ORG): why"),
            Ok(vec![RuleId::ErrorsDoc, RuleId::SymbolOrder])
        );
        assert_eq!(
            rule_ids(" yscope-linter: allow-end(type-params-doc, DOC, DOC003)"),
            Ok(vec![
                RuleId::TypeParamsDoc,
                RuleId::CommentGreedyWrap,
                RuleId::ErrorsDoc,
                RuleId::TraitParamsDoc,
                RuleId::TupleReturnsDoc,
            ])
        );
        assert_eq!(
            rule_ids(" yscope-linter: allow(DOC006, tuple-returns-doc): why"),
            Ok(vec![RuleId::TupleReturnsDoc])
        );
    }

    #[test]
    fn malformed_suppressions_are_rejected() {
        let cases = [
            (
                " yscope-linter: allow(errors-doc)",
                InvalidSuppression::Syntax {
                    kind: SuppressionKind::Allow,
                },
            ),
            (
                " yscope-linter: allow(errors-doc):   ",
                InvalidSuppression::MissingReason {
                    kind: SuppressionKind::Allow,
                },
            ),
            (
                " yscope-linter: allow(): why",
                InvalidSuppression::NoRuleIds {
                    kind: SuppressionKind::Allow,
                },
            ),
            (
                " yscope-linter: allow(errors-doc,): why",
                InvalidSuppression::Syntax {
                    kind: SuppressionKind::Allow,
                },
            ),
            (
                " yscope-linter: deny(errors-doc): why",
                InvalidSuppression::UnknownKind {
                    keyword: "deny".to_owned(),
                },
            ),
            (
                " yscope-linter: allow(parse-error): why",
                InvalidSuppression::Selector {
                    error: InvalidRuleSelector::Meta {
                        text: "parse-error".to_owned(),
                    },
                },
            ),
            (
                " yscope-linter: allow(errors-doc, LNT): why",
                InvalidSuppression::Selector {
                    error: InvalidRuleSelector::Meta {
                        text: "LNT".to_owned(),
                    },
                },
            ),
            (
                " yscope-linter: allow(errors_doc): why",
                InvalidSuppression::Selector {
                    error: InvalidRuleSelector::Unknown {
                        text: "errors_doc".to_owned(),
                    },
                },
            ),
            (
                " yscope-linter: allow(doc002): why",
                InvalidSuppression::Selector {
                    error: InvalidRuleSelector::Unknown {
                        text: "doc002".to_owned(),
                    },
                },
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(rule_ids(text), Err(expected), "{text:?}");
        }
    }

    #[test]
    fn meta_code_in_a_suppression_is_reported_as_not_suppressible() {
        assert_eq!(
            invalid("// yscope-linter: allow(LNT001): reason\nfn f() {}\n"),
            [(
                1,
                "`LNT001` is not a rule and can't be suppressed".to_owned()
            )]
        );
    }

    #[test]
    fn only_plain_comments_are_candidates_and_they_leave_the_comment_stream() {
        let parsed = parse_source(concat!(
            "/// yscope-linter: allow(errors-doc): doc text\n",
            "//! yscope-linter: allow(errors-doc): doc text\n",
            "// yscope-linter: allow(errors-doc): reason\n",
            "// yscope-linter: nonsense\n",
            "fn f() {}\n",
        ));
        let remaining_lines: Vec<_> = parsed
            .comment_lines
            .iter()
            .map(|comment_line| comment_line.line)
            .collect();
        assert_eq!(remaining_lines, [1, 2]);
        assert_eq!(covered_spans(&parsed), ["5"]);
        let invalid_lines: Vec<_> = parsed
            .invalid_suppressions
            .iter()
            .map(|diagnostic| diagnostic.position().line)
            .collect();
        assert_eq!(invalid_lines, [4]);
    }

    #[test]
    fn coverage_is_the_own_line_the_next_line_or_the_next_comment_block() {
        let parsed = parse_source(concat!(
            "let a = b()?; // yscope-linter: allow(errors-doc): trailing\n",
            "// yscope-linter: allow(errors-doc): stacked\n",
            "// yscope-linter: allow(comment-greedy-wrap): next block\n",
            "/// Block line one.\n",
            "/// Block line two.\n",
            "// Another block.\n",
            "// yscope-linter: allow(errors-doc): next line\n",
            "fn f() {}\n",
        ));
        assert_eq!(covered_spans(&parsed), ["1", "4-5", "4-5", "8"]);
    }

    #[test]
    fn apply_drops_covered_findings_of_the_named_rules_only() {
        let parsed = parse_source(concat!(
            "// yscope-linter: allow(comment-greedy-wrap): reason\n",
            "// A block.\n",
            "// More of it.\n",
        ));
        let diagnostics = vec![
            finding(RuleId::CommentGreedyWrap, 3),
            finding(RuleId::ErrorsDoc, 3),
            Diagnostic::new(
                DiagnosticKind::ParseError,
                Position { line: 2, column: 1 },
                "bad".to_owned(),
            ),
        ];
        let kept = parsed
            .suppressions
            .apply(diagnostics.clone(), &RuleSet::all());
        assert_eq!(kept, diagnostics[1..]);
    }

    #[test]
    fn apply_covers_fn_findings_through_the_fn_header() {
        let parsed =
            parse_source("// yscope-linter: allow(errors-doc): reason\n/// Doc.\nfn f() {}\n");
        let fn_header = LineSpan::new(2, 3).expect("valid span");
        let diagnostics = vec![finding(RuleId::ErrorsDoc, 9).with_fn_header(fn_header)];
        assert_eq!(parsed.suppressions.apply(diagnostics, &RuleSet::all()), []);
    }

    #[test]
    fn trailing_suppression_on_the_question_mark_line_of_a_chain_covers_its_finding() {
        let source_text = concat!(
            "self.client\n",
            "    .load() // yscope-linter: allow(errors-doc): not this line\n",
            "    .await?; // yscope-linter: allow(errors-doc): the `?` line\n",
        );
        let diagnostics = vec![finding(RuleId::ErrorsDoc, 3)];
        let kinds: Vec<_> = parse_source(source_text)
            .suppressions
            .apply(diagnostics, &RuleSet::all())
            .iter()
            .map(|diagnostic| (diagnostic.kind(), diagnostic.position().line))
            .collect();
        assert_eq!(kinds, [(DiagnosticKind::UnusedSuppression, 2)]);
    }

    #[test]
    fn apply_reports_unused_suppressions_only_when_their_rules_are_enabled() {
        let source_text = "// yscope-linter: allow(errors-doc): reason\nfn f() {}\n";
        let unused = parse_source(source_text)
            .suppressions
            .apply(Vec::new(), &RuleSet::all());
        let kinds: Vec<_> = unused.iter().map(Diagnostic::kind).collect();
        assert_eq!(kinds, [DiagnosticKind::UnusedSuppression]);

        let rule_set: RuleSet = std::iter::once(RuleId::CommentGreedyWrap).collect();
        assert_eq!(
            parse_source(source_text)
                .suppressions
                .apply(Vec::new(), &rule_set),
            []
        );
    }

    #[test]
    fn every_form_parses_its_rule_ids_and_only_allow_end_may_omit_the_reason() {
        for text in [
            " yscope-linter: allow-item(errors-doc): why",
            " yscope-linter: allow-start(errors-doc): why",
            " yscope-linter: allow-end(errors-doc)",
            " yscope-linter: allow-end(errors-doc): why",
            " yscope-linter: allow-file(errors-doc): why",
        ] {
            assert_eq!(rule_ids(text), Ok(vec![RuleId::ErrorsDoc]), "{text:?}");
        }
        let cases = [
            (
                " yscope-linter: allow-item(errors-doc)",
                InvalidSuppression::Syntax {
                    kind: SuppressionKind::AllowItem,
                },
            ),
            (
                " yscope-linter: allow-start(errors-doc): ",
                InvalidSuppression::MissingReason {
                    kind: SuppressionKind::AllowStart,
                },
            ),
            (
                " yscope-linter: allow-file(errors-doc):",
                InvalidSuppression::MissingReason {
                    kind: SuppressionKind::AllowFile,
                },
            ),
            (
                " yscope-linter: allow-end(errors-doc) why",
                InvalidSuppression::Syntax {
                    kind: SuppressionKind::AllowEnd,
                },
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(rule_ids(text), Err(expected), "{text:?}");
        }
    }

    #[test]
    fn unknown_forms_are_rejected_with_the_valid_forms() {
        for keyword in ["allow-block", "nonsense"] {
            let text = format!(" yscope-linter: {keyword}(errors-doc): why");
            let invalid = rule_ids(&text).expect_err("unknown form");
            assert_eq!(
                invalid,
                InvalidSuppression::UnknownKind {
                    keyword: keyword.to_owned()
                }
            );
            assert_eq!(
                invalid.to_string(),
                format!(
                    "unknown suppression form `{keyword}`; expected one of `allow`, `allow-item`, \
                     `allow-start`, `allow-end`, `allow-file`"
                )
            );
        }
    }

    #[test]
    fn allow_item_covers_its_item_from_the_first_attribute_or_doc_line_through_the_last_line() {
        let source_text = format!(
            "{ITEM_ERRORS_DOC}{ALLOW_ERRORS_DOC}/// Doc.\n#[inline]\nfn f() {{\n    // \
             Inner.\n}}\nfn g() {{}}\n"
        );
        assert_eq!(
            covered_lines(&source_text, RuleId::ErrorsDoc, 8),
            [3, 4, 5, 6, 7]
        );
        assert_eq!(
            covered_lines(&source_text, RuleId::CommentGreedyWrap, 8),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn allow_item_among_attributes_and_doc_comments_covers_its_item() {
        let source_text =
            format!("/// Doc.\n{ITEM_ERRORS_DOC}#[inline]\n// Note.\nfn f() {{}}\nfn g() {{}}\n");
        assert_eq!(
            covered_lines(&source_text, RuleId::ErrorsDoc, 6),
            [1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn allow_item_above_a_method_covers_only_that_method() {
        let source_text = format!(
            "impl S {{\n    {ITEM_ERRORS_DOC}    fn f() {{\n    }}\n\n    fn g() {{}}\n}}\n"
        );
        assert_eq!(covered_lines(&source_text, RuleId::ErrorsDoc, 7), [3, 4]);
    }

    #[test]
    fn allow_item_without_an_item_right_after_it_is_invalid() {
        let no_item = "no item directly follows this `allow-item` suppression; put it on its own \
                       line directly above an item, or among the item's attributes and doc \
                       comments";
        for source_text in [
            format!("{ITEM_ERRORS_DOC}\nfn f() {{}}\n"),
            format!("// Note.\n{ITEM_ERRORS_DOC}// Note.\nfn f() {{}}\n"),
            format!("fn f() {{\n    {ITEM_ERRORS_DOC}    g();\n}}\n"),
            format!("fn f() {{}}\n{ITEM_ERRORS_DOC}"),
        ] {
            let line = source_text
                .lines()
                .position(|line| line.contains("allow-item"))
                .expect("an allow-item line")
                + 1;
            assert_eq!(invalid(&source_text), [(line, no_item.to_owned())]);
        }
    }

    #[test]
    fn trailing_allow_item_is_invalid() {
        assert_eq!(
            invalid(&format!("fn f() {{}} {ITEM_ERRORS_DOC}")),
            [(
                1,
                "an `allow-item` suppression can't follow code on its line; put it on its own \
                 line directly above an item, or among the item's attributes and doc comments"
                    .to_owned()
            )]
        );
    }

    #[test]
    fn rejected_items_are_invalid_suppressions_that_name_the_reason() {
        let lexed = lexer::lex(&format!("{ITEM_ERRORS_DOC}fn f() {{}}\n"));
        let mut parsed = parse(lexed.comment_lines, lexed.header_end, Width::DEFAULT);
        let invalid: Vec<_> = parsed
            .suppressions
            .reject_items("the file failed to parse")
            .iter()
            .map(|diagnostic| (diagnostic.kind(), diagnostic.message().to_owned()))
            .collect();
        assert_eq!(
            invalid,
            [(
                DiagnosticKind::InvalidSuppression,
                "can't locate the item of this `allow-item` suppression: the file failed to parse"
                    .to_owned()
            )]
        );
        assert_eq!(parsed.suppressions.apply(Vec::new(), &RuleSet::all()), []);
    }

    #[test]
    fn region_covers_the_lines_strictly_between_its_start_and_its_end_for_each_rule() {
        let source_text = concat!(
            "// yscope-linter: allow-start(errors-doc, comment-greedy-wrap): reason\n",
            "a\n",
            "// yscope-linter: allow-end(comment-greedy-wrap)\n",
            "b\n",
            "// yscope-linter: allow-end(errors-doc)\n",
            "c\n",
        );
        assert_eq!(
            covered_lines(source_text, RuleId::CommentGreedyWrap, 6),
            [2]
        );
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 6), [2, 3, 4]);
        assert_eq!(invalid(source_text), []);

        let source_text = concat!(
            "// yscope-linter: allow-start(errors-doc): reason\n",
            "// yscope-linter: allow-start(comment-greedy-wrap): reason\n",
            "a\n",
            "// yscope-linter: allow-end(comment-greedy-wrap)\n",
            "b\n",
            "// yscope-linter: allow-end(errors-doc)\n",
        );
        assert_eq!(
            covered_lines(source_text, RuleId::CommentGreedyWrap, 6),
            [3]
        );
        assert_eq!(
            covered_lines(source_text, RuleId::ErrorsDoc, 6),
            [2, 3, 4, 5]
        );
        assert_eq!(invalid(source_text), []);
    }

    #[test]
    fn regions_of_one_start_closed_by_one_end_are_one_suppression() {
        let source_text = concat!(
            "// yscope-linter: allow-start(errors-doc, comment-greedy-wrap): reason\n",
            "a\n",
            "// yscope-linter: allow-end(comment-greedy-wrap, errors-doc)\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["(1, 3)"]);
        assert_eq!(
            unused_messages(source_text),
            [
                "this region suppression of comment-greedy-wrap, errors-doc covers no finding \
                 between lines 1 and 3; remove it"
            ]
        );
    }

    #[test]
    fn region_start_without_an_end_is_invalid_at_the_start() {
        let source_text = format!("a\n{START_ERRORS_DOC}b\n");
        assert_eq!(
            invalid(&source_text),
            [(
                2,
                "this `allow-start` of errors-doc has no matching `allow-end`; close it with `// \
                 yscope-linter: allow-end(errors-doc)`"
                    .to_owned()
            )]
        );
        assert_eq!(
            covered_lines(&source_text, RuleId::ErrorsDoc, 3),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn region_end_without_an_open_start_for_its_rule_is_invalid() {
        let source_text = concat!(
            "// yscope-linter: allow-start(errors-doc): reason\n",
            "a\n",
            "// yscope-linter: allow-end(errors-doc, comment-greedy-wrap)\n",
            "// yscope-linter: allow-end(errors-doc)\n",
        );
        assert_eq!(
            invalid(source_text),
            [
                (
                    3,
                    "this `allow-end` of comment-greedy-wrap closes no open region; open it with \
                     `allow-start` first"
                        .to_owned()
                ),
                (
                    4,
                    "this `allow-end` of errors-doc closes no open region; open it with \
                     `allow-start` first"
                        .to_owned()
                ),
            ]
        );
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 4), [2]);
    }

    #[test]
    fn second_start_of_an_open_rule_is_invalid_and_the_first_region_stays_open() {
        let source_text = format!("{START_ERRORS_DOC}a\n{START_ERRORS_DOC}b\n{END_ERRORS_DOC}c\n");
        assert_eq!(
            invalid(&source_text),
            [(
                3,
                "`errors-doc` already has a region open from line 1; end it with `allow-end` first"
                    .to_owned()
            )]
        );
        assert_eq!(covered_lines(&source_text, RuleId::ErrorsDoc, 6), [2, 3, 4]);
    }

    #[test]
    fn allow_file_in_the_header_covers_the_whole_file() {
        let source_text = format!(
            "//! Crate docs.\n#![allow(dead_code)]\n\n/* Block. */\n// \
             Note.\n{FILE_ERRORS_DOC}/// Doc.\nfn f() {{}}\n"
        );
        assert_eq!(invalid(&source_text), []);
        assert_eq!(
            covered_lines(&source_text, RuleId::ErrorsDoc, 100),
            (1..=100).collect::<Vec<_>>()
        );
        assert_eq!(
            covered_lines(&source_text, RuleId::CommentGreedyWrap, 3),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn allow_file_after_the_header_is_invalid() {
        let misplaced = "an `allow-file` suppression must be in the file header, before the first \
                         item and its attributes and doc comments";
        for source_text in [
            format!("fn f() {{}}\n{FILE_ERRORS_DOC}"),
            format!("/// Doc.\n{FILE_ERRORS_DOC}fn f() {{}}\n"),
            format!("#[derive(Debug)]\n{FILE_ERRORS_DOC}struct S;\n"),
            format!("use a::b; {FILE_ERRORS_DOC}"),
        ] {
            let line = source_text.lines().count();
            let line = source_text
                .lines()
                .position(|text| text.contains("allow-file"))
                .map_or(line, |index| index + 1);
            assert_eq!(invalid(&source_text), [(line, misplaced.to_owned())]);
        }
    }

    #[test]
    fn unused_item_region_and_file_suppressions_are_reported() {
        assert_eq!(
            unused_messages(&format!("{ITEM_ERRORS_DOC}fn f() {{\n}}\n")),
            [
                "this `allow-item` suppression of errors-doc covers no finding in its item on \
                 lines 2-3; remove it"
            ]
        );
        assert_eq!(
            unused_messages(&format!("{START_ERRORS_DOC}a\n{END_ERRORS_DOC}")),
            [
                "this region suppression of errors-doc covers no finding between lines 1 and 3; \
                 remove it"
            ]
        );
        assert_eq!(
            unused_messages(FILE_ERRORS_DOC),
            [
                "this `allow-file` suppression of errors-doc covers no finding in the file; \
                 remove it"
            ]
        );
        let rule_set: RuleSet = std::iter::once(RuleId::CommentGreedyWrap).collect();
        assert_eq!(
            parse_source(FILE_ERRORS_DOC)
                .suppressions
                .apply(Vec::new(), &rule_set),
            []
        );
    }

    #[test]
    fn own_line_allow_above_a_multi_line_statement_covers_the_whole_statement() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    self.audit\n",
            "        .record(&job)\n",
            "        .await?;\n",
            "    g()?;\n",
            "}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["3-5"]);
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 7), [3, 4, 5]);
    }

    #[test]
    fn own_line_allow_above_a_one_line_statement_covers_only_that_line() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    a()?;\n",
            "    b()?;\n",
            "}\n",
        );
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 5), [3]);
    }

    #[test]
    fn allow_above_or_among_a_statements_attributes_covers_through_its_end() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    #[allow(unused)]\n",
            "    let w = c(\n",
            "        1,\n",
            "    )?;\n",
            "}\n",
        );
        assert_eq!(
            covered_lines(source_text, RuleId::ErrorsDoc, 7),
            [3, 4, 5, 6]
        );
        let source_text = concat!(
            "fn f() {\n",
            "    #[allow(unused)]\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    let w = c(\n",
            "        1,\n",
            "    )?;\n",
            "}\n",
        );
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 7), [4, 5, 6]);
    }

    #[test]
    fn allow_above_a_block_expression_covers_its_nested_statements_and_comments() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc, comment-greedy-wrap): reason\n",
            "    let x = match y {\n",
            "        Some(z) => z.load()?,\n",
            "        None => {\n",
            "            // A comment that ends\n",
            "            // early.\n",
            "            b()?\n",
            "        }\n",
            "    };\n",
            "    c()?;\n",
            "}\n",
        );
        let statement_lines: Vec<usize> = (3..=10).collect();
        assert_eq!(
            covered_lines(source_text, RuleId::ErrorsDoc, 12),
            statement_lines
        );
        assert_eq!(
            covered_lines(source_text, RuleId::CommentGreedyWrap, 12),
            statement_lines
        );
    }

    #[test]
    fn allow_above_an_item_or_inside_a_statement_covers_one_line() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(comment-greedy-wrap): reason\n",
            "    fn g() {\n",
            "        // inner\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            covered_lines(source_text, RuleId::CommentGreedyWrap, 6),
            [3]
        );
        let source_text = concat!(
            "// yscope-linter: allow(comment-greedy-wrap): reason\n",
            "const C: [u8; 2] = [\n",
            "    1,\n",
            "    2,\n",
            "];\n",
        );
        assert_eq!(
            covered_lines(source_text, RuleId::CommentGreedyWrap, 5),
            [2]
        );
        let source_text = concat!(
            "fn f() {\n",
            "    self.audit\n",
            "        // yscope-linter: allow(errors-doc): reason\n",
            "        .record(&job)\n",
            "        .await?;\n",
            "}\n",
        );
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 6), [4]);
    }

    #[test]
    fn allow_extends_only_through_statements_that_start_its_line() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(comment-greedy-wrap): reason\n",
            "    fn g() { let c = || {\n",
            "        // A comment that ends\n",
            "        // early.\n",
            "    }; }\n",
            "}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["3"]);
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    a()?; b(\n",
            "        1,\n",
            "    )?;\n",
            "}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["3"]);
    }

    #[test]
    fn allow_above_a_comment_block_before_a_statement_covers_only_the_block() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    // Records the job.\n",
            "    self.audit\n",
            "        .record()?;\n",
            "}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["3"]);
    }

    #[test]
    fn stacked_allows_above_a_statement_cover_the_same_statement() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    // yscope-linter: allow(comment-greedy-wrap): reason\n",
            "    self.audit\n",
            "        .record()\n",
            "        .await?;\n",
            "}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["4-6", "4-6"]);
    }

    #[test]
    fn allow_above_a_statement_in_an_unparsable_file_covers_one_line() {
        let source_text =
            "fn f() {\n    // yscope-linter: allow(errors-doc): reason\n    a(\n    )?;\n";
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 4), [3]);
        assert_eq!(invalid(source_text), []);
    }

    #[test]
    fn unused_allow_above_a_multi_line_statement_names_its_lines() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): reason\n",
            "    self.audit\n",
            "        .record(&job)\n",
            "        .await?;\n",
            "}\n",
        );
        assert_eq!(
            unused_messages(source_text),
            ["this suppression of errors-doc covers no finding on lines 3-5; remove it"]
        );
    }

    #[test]
    fn trailing_allow_on_a_statements_first_line_covers_only_that_line() {
        let source_text = concat!(
            "fn f() {\n",
            "    self.audit // yscope-linter: allow(errors-doc): reason\n",
            "        .record()?;\n",
            "}\n",
        );
        assert_eq!(covered_lines(source_text, RuleId::ErrorsDoc, 4), [2]);
    }

    #[test]
    fn rustfmt_wrapped_reason_continues_and_covers_the_statement_below() {
        let source_text = concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(errors-doc): the audit log documents its own errors, and \
             the caller\n",
            "    // reports them to the user\n",
            "    self.audit\n",
            "        .record(&job)\n",
            "        .await?;\n",
            "}\n",
        );
        let parsed = parse_source(source_text);
        assert_eq!(covered_spans(&parsed), ["4-6"]);
        assert_eq!(parsed.comment_lines, []);
        assert_eq!(parsed.invalid_suppressions, []);
    }

    #[test]
    fn reason_continues_while_the_line_above_is_full() {
        let source_text = format!(
            "{}{}// c\n// Block.\nfn f() {{}}\n",
            padded("// yscope-linter: allow(errors-doc): ", 97),
            padded("// ", 100),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["4"]);
        assert_eq!(remaining_lines(&source_text), [4]);

        let source_text = format!(
            "{}// more\nfn f() {{}}\n",
            padded("// yscope-linter: allow(errors-doc): ", 104),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["3"]);
    }

    #[test]
    fn reason_ends_where_the_next_word_fits_on_the_line_above() {
        let source_text = format!(
            "{}// more\nfn f() {{}}\n",
            padded("// yscope-linter: allow(errors-doc): ", 95),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["2"]);
        assert_eq!(remaining_lines(&source_text), [2]);
    }

    #[test]
    fn hand_aligned_block_after_a_short_reason_is_covered_whatever_its_indent() {
        let source_text = concat!(
            "// yscope-linter: allow(comment-greedy-wrap): the sample below is aligned by hand\n",
            "//     magic   4 bytes\n",
            "//     length  4 bytes\n",
            "fn f() {}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["2-3"]);
        assert_eq!(remaining_lines(source_text), [2, 3]);

        let source_text = concat!(
            "// yscope-linter: allow(comment-greedy-wrap): the sample below is aligned by hand\n",
            "//\n",
            "//     magic   4 bytes\n",
            "//     length  4 bytes\n",
            "fn f() {}\n",
        );
        assert_eq!(covered_spans(&parse_source(source_text)), ["2-4"]);
        assert_eq!(remaining_lines(source_text), [2, 3, 4]);
    }

    #[test]
    fn empty_line_ends_a_full_reason_and_starts_the_covered_block() {
        let source_text = format!(
            "{}//\n// Layout of a\n// frame:\nfn f() {{}}\n",
            padded("// yscope-linter: allow(comment-greedy-wrap): ", 100),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["2-4"]);
        assert_eq!(remaining_lines(&source_text), [2, 3, 4]);
    }

    #[test]
    fn code_span_moves_as_a_whole_when_measuring_fill() {
        let source_text = format!(
            "{}// `foo bar` baz\nfn f() {{}}\n",
            padded("// yscope-linter: allow(errors-doc): ", 92),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["3"]);
        assert_eq!(remaining_lines(&source_text), Vec::<usize>::new());
    }

    #[test]
    fn width_decides_whether_a_reason_line_is_full() {
        let source_text = format!(
            "{}// reports them\nfn f() {{}}\n",
            padded("// yscope-linter: allow(errors-doc): ", 95),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["3"]);
        let width = Width::new(NonZeroUsize::new(120).expect("120 is non-zero"));
        assert_eq!(covered_spans(&parse_source_at(&source_text, width)), ["2"]);
    }

    #[test]
    fn stacked_allows_with_continued_reasons_cover_the_same_statement() {
        let source_text = format!(
            "fn f() {{\n{}    // more\n{}    // more\n    self.audit\n        .record()\n        \
             .await?;\n}}\n",
            padded("    // yscope-linter: allow(errors-doc): ", 100),
            padded("    // yscope-linter: allow(comment-greedy-wrap): ", 100),
        );
        let parsed = parse_source(&source_text);
        assert_eq!(covered_spans(&parsed), ["6-8", "6-8"]);
        assert_eq!(parsed.invalid_suppressions, []);
        assert_eq!(parsed.comment_lines, []);
    }

    #[test]
    fn candidate_after_a_full_reason_line_is_a_suppression_of_its_own() {
        let source_text = format!(
            "{}// yscope-linter: allow(comment-greedy-wrap): reason\n// A block.\n",
            padded("// yscope-linter: allow(errors-doc): ", 100),
        );
        assert_eq!(covered_spans(&parse_source(&source_text)), ["3", "3"]);
    }

    #[test]
    fn allow_item_region_and_misplaced_reasons_may_continue() {
        let source_text = format!(
            "{}// more\nfn f() {{\n}}\n",
            padded("// yscope-linter: allow-item(errors-doc): ", 100),
        );
        assert_eq!(covered_lines(&source_text, RuleId::ErrorsDoc, 5), [3, 4]);
        assert_eq!(invalid(&source_text), []);

        let source_text = format!(
            "{}// more\na\n{END_ERRORS_DOC}",
            padded("// yscope-linter: allow-start(errors-doc): ", 100),
        );
        assert_eq!(invalid(&source_text), []);
        assert_eq!(remaining_lines(&source_text), Vec::<usize>::new());

        let source_text = format!(
            "fn f() {{}}\n{}// more\n",
            padded("// yscope-linter: allow-file(errors-doc): ", 100),
        );
        assert_eq!(remaining_lines(&source_text), Vec::<usize>::new());
        assert_eq!(
            invalid(&source_text),
            [(
                2,
                "an `allow-file` suppression must be in the file header, before the first item \
                 and its attributes and doc comments"
                    .to_owned()
            )]
        );
    }

    #[test]
    fn invalid_reasonless_or_trailing_suppressions_have_no_continuation() {
        let indent = " ".repeat(64);
        for source_text in [
            format!(
                "{}{indent}// more\n",
                padded("// yscope-linter: allow(errors_doc): ", 100)
            ),
            format!("{indent}// yscope-linter: allow-end(errors-doc)\n{indent}// more\n"),
            format!("{indent}// yscope-linter: allow(errors-doc):\n{indent}// more\n"),
            format!(
                "{}// more\n",
                padded("a(); // yscope-linter: allow(errors-doc): ", 100)
            ),
        ] {
            assert_eq!(remaining_lines(&source_text), [2], "{source_text:?}");
        }
    }

    #[test]
    fn continuation_needs_the_same_block() {
        let suppression = padded("// yscope-linter: allow(errors-doc): ", 100);
        let source_text = format!("{suppression}  // more\nfn f() {{}}\n");
        assert_eq!(remaining_lines(&source_text), [2]);
        assert_eq!(covered_spans(&parse_source(&source_text)), ["2"]);

        let source_text = format!("{suppression}/// Doc.\n/// More.\nfn f() {{}}\n");
        assert_eq!(remaining_lines(&source_text), [2, 3]);
        assert_eq!(covered_spans(&parse_source(&source_text)), ["2-3"]);
    }

    /// Parses the suppressions of `source_text` as [`parse_source`] does, then takes the rules
    /// confirmed per statement out of the `allow` suppressions in its fns' headers.
    ///
    /// # Returns
    ///
    /// A tuple containing:
    ///
    /// * The parsed comments.
    /// * The line and message of each statement rule rejection, sorted.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse, or if a rejection is for a rule other than
    /// `errors-doc-opaque`.
    fn statement_rejections(source_text: &str) -> (ParsedComments, Vec<(usize, String)>) {
        let lexed = lexer::lex(source_text);
        let mut parsed = parse(lexed.comment_lines, lexed.header_end, Width::DEFAULT);
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let mut rejections = std::mem::take(&mut parsed.statement_rule_rejections);
        parsed
            .suppressions
            .reject_header_statement_rules(&item_lines::fn_headers(&syntax_tree), &mut rejections);
        let mut lines: Vec<(usize, String)> = rejections
            .into_iter()
            .map(|rejection| {
                assert_eq!(rejection.rule_id, RuleId::ErrorsDocOpaque);
                let diagnostic = rejection.into_diagnostic();
                (diagnostic.position().line, diagnostic.message().to_owned())
            })
            .collect();
        lines.sort();
        (parsed, lines)
    }

    #[test]
    fn sets_do_not_name_rules_confirmed_per_statement() {
        let directive = Directive::parse(" yscope-linter: allow(DOC): why").expect("valid");
        assert_eq!(
            directive.rule_ids,
            [
                RuleId::CommentGreedyWrap,
                RuleId::ErrorsDoc,
                RuleId::TraitParamsDoc,
                RuleId::TupleReturnsDoc,
                RuleId::TypeParamsDoc,
            ]
        );
        assert_eq!(
            directive.set_only_statement_rules,
            [SetOnlyRule {
                rule_id: RuleId::ErrorsDocOpaque,
                set: CodeSet::Doc,
            }]
        );
        for text in [
            " yscope-linter: allow(DOC, errors-doc-opaque): why",
            " yscope-linter: allow(DOC005, DOC): why",
        ] {
            let directive = Directive::parse(text).expect("valid");
            assert!(
                directive.rule_ids.contains(&RuleId::ErrorsDocOpaque),
                "{text}"
            );
            assert_eq!(directive.set_only_statement_rules, [], "{text}");
        }
        let (parsed, rejections) = statement_rejections(concat!(
            "fn f() {\n",
            "    // yscope-linter: allow(DOC): why\n",
            "    g();\n",
            "}\n",
        ));
        assert_eq!(
            rejections,
            [(
                2,
                "the set `DOC` doesn't name `errors-doc-opaque` (DOC005), whose sites are \
                 confirmed one statement at a time; name it by its name or code"
                    .to_owned()
            )]
        );
        assert_eq!(parsed.invalid_suppressions, []);
        assert_eq!(covered_spans(&parsed), ["3"]);
    }

    #[test]
    fn set_rejections_outside_statements_name_the_sets_other_rules() {
        let message = |form: &str| {
            format!(
                "the set `DOC` doesn't name `errors-doc-opaque` (DOC005), whose sites are \
                 confirmed one statement at a time, which {form} can't do; name the set's other \
                 rules instead (`DOC001`, `DOC002`, `DOC003`, `DOC004`, `DOC006`), and for each \
                 site, put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line \
                 above the statement, or at the end of the line of the site"
            )
        };
        let (parsed, rejections) = statement_rejections(concat!(
            "// yscope-linter: allow-file(DOC): why\n",
            "// yscope-linter: allow-item(DOC): why\n",
            "fn f() {\n",
            "    // yscope-linter: allow-start(DOC): why\n",
            "    g();\n",
            "    // yscope-linter: allow-end(DOC)\n",
            "}\n",
            "// yscope-linter: allow(DOC): why\n",
            "/// Doc.\n",
            "fn h() {}\n",
            "fn i() { // yscope-linter: allow(DOC): why\n",
            "}\n",
        ));
        assert_eq!(
            rejections,
            [
                (1, message("`allow-file`")),
                (2, message("`allow-item`")),
                (4, message("`allow-start`")),
                (6, message("`allow-end`")),
                (8, message("an `allow` in a fn's header")),
                (11, message("an `allow` in a fn's header")),
            ]
        );
        assert_eq!(parsed.invalid_suppressions, []);
    }

    #[test]
    fn broad_forms_cannot_name_rules_confirmed_per_statement() {
        let placement = "put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own \
                         line above the statement, or at the end of the line of the site";
        let message = |keyword: &str| {
            format!(
                "`{keyword}` can't confirm `errors-doc-opaque` (DOC005) sites, which are \
                 confirmed one statement at a time; {placement}"
            )
        };
        let (parsed, rejections) = statement_rejections(concat!(
            "// yscope-linter: allow-file(errors-doc-opaque): why\n",
            "// yscope-linter: allow-item(errors-doc-opaque): why\n",
            "fn f() {\n",
            "    // yscope-linter: allow-start(DOC005): why\n",
            "    g();\n",
            "    // yscope-linter: allow-end(errors-doc-opaque)\n",
            "}\n",
        ));
        assert_eq!(
            rejections,
            [
                (1, message("allow-file")),
                (2, message("allow-item")),
                (4, message("allow-start")),
                (6, message("allow-end")),
            ]
        );
        assert_eq!(parsed.invalid_suppressions, []);
        assert_eq!(covered_spans(&parsed), Vec::<String>::new());
        assert_eq!(parsed.suppressions.unlocated_items, []);

        let (parsed, rejections) = statement_rejections(concat!(
            "// yscope-linter: allow-item(errors-doc, errors-doc-opaque): why\n",
            "fn f() {}\n",
        ));
        assert_eq!(rejections, [(1, message("allow-item"))]);
        assert_eq!(
            parsed
                .suppressions
                .unlocated_items
                .iter()
                .map(|item| item.rule_ids.clone())
                .collect::<Vec<_>>(),
            [vec![RuleId::ErrorsDoc]]
        );
    }

    #[test]
    fn allows_in_fn_headers_cannot_name_rules_confirmed_per_statement() {
        let header_message = "an `allow` in a fn's header can't confirm `errors-doc-opaque` \
                              (DOC005) sites, which are confirmed one statement at a time; put \
                              `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own \
                              line above the statement, or at the end of the line of the site, \
                              splitting a one-line fn first";
        let allow = "// yscope-linter: allow(errors-doc-opaque): why\n";
        for (source_text, rejected_line) in [
            (format!("{allow}/// Doc.\nfn f() {{\n    g()?;\n}}\n"), 1),
            (
                format!("/// Doc.\n{allow}/// More.\nfn f() {{\n    g()?;\n}}\n"),
                2,
            ),
            (format!("#[inline]\n{allow}fn f() {{\n    g()?;\n}}\n"), 2),
            (
                "fn f() { // yscope-linter: allow(errors-doc-opaque): why\n    g()?;\n}\n"
                    .to_owned(),
                1,
            ),
            (
                format!("impl S {{\n    {allow}    fn f() {{\n        g()?;\n    }}\n}}\n"),
                2,
            ),
            (
                format!("fn f() {{\n    {allow}    fn inner() {{}}\n}}\n"),
                2,
            ),
        ] {
            let (parsed, rejections) = statement_rejections(&source_text);
            assert_eq!(
                rejections,
                [(rejected_line, header_message.to_owned())],
                "{source_text:?}"
            );
            assert_eq!(parsed.suppressions.suppressions, [], "{source_text:?}");
        }
        for source_text in [
            format!("fn f() {{\n    {allow}    g()?;\n}}\n"),
            "fn f() {\n    g()?; // yscope-linter: allow(errors-doc-opaque): why\n}\n".to_owned(),
            format!(
                "fn f() {{\n    {allow}    let x = {{\n        fn helper() {{}}\n        \
                 g()?\n    }};\n}}\n"
            ),
        ] {
            let (parsed, rejections) = statement_rejections(&source_text);
            assert_eq!(rejections, [], "{source_text:?}");
            assert_eq!(parsed.suppressions.suppressions.len(), 1, "{source_text:?}");
        }
        let (parsed, rejections) = statement_rejections(
            "// yscope-linter: allow(errors-doc, errors-doc-opaque): why\nfn f() {}\n",
        );
        assert_eq!(rejections, [(1, header_message.to_owned())]);
        assert_eq!(
            parsed
                .suppressions
                .suppressions
                .iter()
                .map(|suppression| suppression.rule_ids.clone())
                .collect::<Vec<_>>(),
            [vec![RuleId::ErrorsDoc]]
        );
    }
}
