//! Selecting a docstring's `# Errors` section and parsing its subsections into the errors and the
//! forwarded calls they document.

use crate::diagnostic::Position;
use crate::doc::doc_lines::DocLine;
use crate::doc::links;
use crate::doc::links::LinkDefinitions;
use crate::doc::links::Reference;
use crate::doc::links::ReferenceKind;
use crate::doc::section;
use crate::doc::section::Bullet;
use crate::doc::section::DocSection;
use crate::doc::section::SectionContent;
use crate::syntax::symbol_path::SymbolPath;
use crate::syntax::symbol_path::WrittenPath;
use crate::syntax::symbol_path::is_upper_camel_case;

/// The title of the subsection that documents the errors a fn builds and returns.
pub const RETURNED_DIRECTLY: &str = "Returned directly";

/// The title of the subsection that documents the calls whose errors a fn forwards.
pub const FORWARDED_FROM_CALLS: &str = "Forwarded from calls";

/// The title of the subsection that documents the errors in values that `errors-doc` can't
/// attribute.
pub const FORWARDED_FROM_VALUES: &str = "Forwarded from values";

/// The sentence that is the whole `# Errors` section of a trait method declaration whose
/// implementations document their errors.
pub const IMPLEMENTATIONS_SENTENCE: &str = "Implementations document their errors.";

/// The phrase after a head that starts the clause naming the callable that builds the error.
pub const RETURNED_FROM: &str = " returned from";

/// What a fn's `# Errors` section documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorsSection {
    /// The position of the `# Errors` header.
    pub header: Position,

    /// The level of the `# Errors` header, such as 1 for `# Errors`.
    pub level: usize,

    pub shape: SectionShape,

    /// The position of the section's first line outside fences and link reference definitions, if
    /// any.
    pub first_content: Option<Position>,

    /// The prose paragraphs before the first subsection.
    pub preamble_prose: Vec<String>,

    /// The subsections whose title is a known one, up to case and a trailing `:`, in source order.
    pub subsections: Vec<SubsectionHeader>,

    /// The bullets that document an error the fn returns directly.
    pub direct_bullets: Vec<DirectBullet>,

    /// The bullets that document an error that a callable whose body `errors-doc` can't read
    /// builds.
    pub builder_bullets: Vec<BuilderBullet>,

    /// The bullets that document a call whose errors the fn forwards.
    pub call_bullets: Vec<CallBullet>,

    pub format_findings: Vec<FormatFinding>,
}

/// The overall shape of an `# Errors` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionShape {
    /// The section has subsection headers.
    Subsections,

    /// The section has prose or bullets, but no subsection header. `is_contract_sentence` tells
    /// whether its content is exactly [`IMPLEMENTATIONS_SENTENCE`].
    NoSubsections { is_contract_sentence: bool },

    /// The section has no content.
    Empty,
}

/// The kinds of subsections of an `# Errors` section, in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SubsectionKind {
    ReturnedDirectly,
    ForwardedFromCalls,
    ForwardedFromValues,
}

impl SubsectionKind {
    /// Every kind, in order.
    const ALL: [Self; 3] = [
        Self::ReturnedDirectly,
        Self::ForwardedFromCalls,
        Self::ForwardedFromValues,
    ];

    /// # Returns
    ///
    /// The subsection's title.
    pub const fn title(self) -> &'static str {
        match self {
            Self::ReturnedDirectly => RETURNED_DIRECTLY,
            Self::ForwardedFromCalls => FORWARDED_FROM_CALLS,
            Self::ForwardedFromValues => FORWARDED_FROM_VALUES,
        }
    }

    /// # Returns
    ///
    /// The heading of the subsection in an `Errors` section at `level`, such as
    /// `## Returned directly` for `# Errors`.
    pub fn heading(self, level: usize) -> String {
        format!("{} {}", "#".repeat(level + 1), self.title())
    }

    /// # Returns
    ///
    /// The kind whose title is exactly `title`, or [`None`] if there is none.
    fn of_title(title: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.title() == title)
    }

    /// # Returns
    ///
    /// The kind whose title equals `title` up to case and a trailing `:`, or [`None`] if there is
    /// none.
    fn resembling(title: &str) -> Option<Self> {
        let title = title.trim_end_matches(':').trim_end();
        Self::ALL
            .into_iter()
            .find(|kind| kind.title().eq_ignore_ascii_case(title))
    }
}

/// A subsection header of an `# Errors` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubsectionHeader {
    pub kind: SubsectionKind,
    pub position: Position,
}

/// How far a bullet is checked against the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulletStatus {
    /// The bullet is well formed and in the subsection it belongs to, so it is checked fully.
    Placed,

    /// The bullet is well formed but in the other subsection, which a finding reports. It documents
    /// what it names, and gets no other finding.
    Misplaced,

    /// The bullet has a format finding. It documents what it names, and gets no other finding.
    Malformed,
}

/// A bullet that documents an error the fn returns directly, such as
/// ``* [`Error::NotFound`] if ...`` or ``* [`DbError::Corrupted`], as [`Error`], if ...``.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectBullet {
    /// The link the bullet starts with.
    pub head: SymbolPath,

    /// Whether the head as written starts with `::`, `crate` or `super`.
    pub is_rooted: bool,

    /// The targets of the bullet's `, as [..]` clause, or [`None`] if it has none. A target that
    /// isn't a linked path gets a format finding and is left out.
    pub as_targets: Option<Vec<SymbolPath>>,

    pub status: BulletStatus,
    pub position: Position,
}

impl DirectBullet {
    /// # Returns
    ///
    /// The bullet's head and `as` clause as written, such as ``[`X::V`], as [`E`]``.
    pub fn quoted(&self) -> String {
        format!(
            "[`{}`]{}",
            self.head,
            quoted_as_clause(self.as_targets.as_deref())
        )
    }
}

/// A bullet that documents an error that a callable builds, by its type and the callable, such as
/// ``* [`Error`] returned from `not_found` if ...`` or
/// ``* [`Inner`] returned from [`errors::too_large`], as [`Error`], if ...``.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuilderBullet {
    /// The link the bullet starts with.
    pub head: SymbolPath,

    /// Whether the head as written starts with `::`, `crate` or `super`.
    pub is_rooted: bool,

    /// The function in a link, or the parameter in a code span, that `returned from` names.
    pub builder: SymbolPath,

    /// Whether the builder as written starts with `::`, `crate` or `super`.
    pub is_builder_rooted: bool,

    /// Whether the clause names the builder in a bare code span rather than a link.
    pub is_code_span: bool,

    /// The targets of the bullet's `, as [..]` clause, or [`None`] if it has none.
    pub as_targets: Option<Vec<SymbolPath>>,

    pub status: BulletStatus,
    pub position: Position,
}

impl BuilderBullet {
    /// # Returns
    ///
    /// The clause's builder as written: a link, such as ``[`errors::not_found`]``, or a code span,
    /// such as `` `not_found` ``.
    pub fn builder_reference(&self) -> String {
        if self.is_code_span {
            format!("`{}`", self.builder)
        } else {
            format!("[`{}`]", self.builder)
        }
    }

    /// # Returns
    ///
    /// The bullet's head, `returned from` clause and `as` clause as written, such as
    /// ``[`Inner`] returned from `too_large`, as [`Error`]``.
    pub fn quoted(&self) -> String {
        format!(
            "[`{}`]{RETURNED_FROM} {}{}",
            self.head,
            self.builder_reference(),
            quoted_as_clause(self.as_targets.as_deref())
        )
    }
}

/// A bullet that documents a call whose errors the fn forwards, such as ``* [`load`]'s errors.``,
/// ``* `tx`'s errors.`` or ``* [`load`]'s errors, as [`Error::Load`].``.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallBullet {
    /// The linked function, or the parameter in a code span, that the bullet starts with.
    pub callee: SymbolPath,

    /// Whether the callee as written starts with `::`, `crate` or `super`.
    pub is_rooted: bool,

    /// Whether the bullet starts with a bare code span rather than a link.
    pub is_code_span: bool,

    /// The targets of the bullet's `, as [..]` clause, or [`None`] if it has none. A target that
    /// isn't a linked path gets a format finding and is left out.
    pub as_targets: Option<Vec<SymbolPath>>,

    pub status: BulletStatus,
    pub position: Position,
}

impl CallBullet {
    /// # Returns
    ///
    /// The bullet's reference as written: a link, such as ``[`load`]``, or a code span, such as
    /// `` `tx` ``.
    pub fn reference(&self) -> String {
        if self.is_code_span {
            format!("`{}`", self.callee)
        } else {
            format!("[`{}`]", self.callee)
        }
    }

    /// # Returns
    ///
    /// The bullet's reference, wording and `as` clause as written, such as
    /// ``[`load`]'s errors, as [`E::V`]``.
    pub fn quoted(&self) -> String {
        format!(
            "{}{CALL_WORDING}{}",
            self.reference(),
            quoted_as_clause(self.as_targets.as_deref())
        )
    }
}

/// A problem with the section's format rather than with its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatFinding {
    pub kind: FormatFindingKind,
    pub position: Position,
}

/// A function that a bullet names: a link, or a parameter in a code span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalleeReference {
    pub path: SymbolPath,

    /// Whether the bullet names the function in a bare code span rather than a link.
    pub is_code_span: bool,
}

impl CalleeReference {
    /// # Returns
    ///
    /// The reference as a bullet writes it: a link, such as ``[`load`]``, or a code span, such as
    /// `` `tx` ``.
    pub fn quoted(&self) -> String {
        if self.is_code_span {
            format!("`{}`", self.path)
        } else {
            format!("[`{}`]", self.path)
        }
    }
}

/// The kinds of [`FormatFinding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatFindingKind {
    /// A subsection's `title` isn't one of the three. `suggestion` is the title it differs from
    /// only in case or by a trailing `:`, if any.
    UnknownSubsection {
        title: String,
        suggestion: Option<SubsectionKind>,
    },

    /// A subsection header is at `level` rather than one level below the `# Errors` header.
    SubsectionLevel { kind: SubsectionKind, level: usize },

    /// A subsection comes after one that it goes before.
    SubsectionOrder { kind: SubsectionKind },

    /// A second subsection of the same kind.
    DuplicateSubsection { kind: SubsectionKind },

    /// A subsection has no top-level bullet, or, for `Forwarded from values`, no content.
    EmptySubsection { kind: SubsectionKind },

    /// A top-level bullet comes before the first subsection.
    BulletOutsideSubsection,

    /// A `Returned directly` bullet doesn't start with a link to the error it documents.
    UnlinkedHead,

    /// A `Returned directly` bullet names several errors, such as ``[`A`] or [`B`] if ...``.
    MultipleHeads { heads: Vec<SymbolPath> },

    /// A `Returned directly` bullet's `returned from` names no parameter in a one-segment code span
    /// and no linked function.
    UnnamedBuilder,

    /// A `Forwarded from calls` bullet names no function. `code_names` are the one-segment bare
    /// code spans in it, such as `` `decode` ``, which may name a callable parameter.
    UnnamedCall { code_names: Vec<String> },

    /// A `Forwarded from calls` bullet names `path`, which is a type rather than a function.
    ForwardNamesType { path: SymbolPath },

    /// A `Forwarded from calls` bullet names several functions, such as
    /// ``[`a`] and [`b`]'s errors``.
    MultipleCallees { callees: Vec<SymbolPath> },

    /// A `Forwarded from calls` bullet that names `callee` isn't worded ``[`callee`]'s errors``,
    /// optionally followed by an `as` clause and by free text after a comma.
    MalformedCallBullet { callee: CalleeReference },

    /// An `as` target isn't a linked path, such as a literal `[..]`.
    UnlinkedAsTarget,

    /// A `Forwarded from calls` bullet without `as` comes after one with `as`.
    CallBulletOrder,

    /// A second `# Errors` header at the same level.
    DuplicateSection,
}

/// Finds and parses the fn's `# Errors` section, as [`section::find`] selects it, with its
/// subsections as [`section::DocSection::split`] finds them for the three known titles and the
/// titles that resemble them. Another `# Errors` header of the same level becomes a
/// duplicate-section format finding.
///
/// The section's shape decides how it is read:
///
/// * Bullets before the first subsection, or in a section without subsections, get a format finding
///   and document nothing. Prose there is kept but documents nothing.
/// * With subsections, each one is read by its kind. A header deeper than a `Forwarded from values`
///   header whose title is none of the three exactly is part of that subsection's content.
/// * A section without subsections, or without content at all, documents nothing.
///
/// # Returns
///
/// The parsed section, or [`None`] if the docstring has no `# Errors` section.
pub fn parse(doc_lines: &[DocLine]) -> Option<ErrorsSection> {
    let doc_section = section::find(doc_lines, "Errors")?;
    let texts: Vec<&str> = doc_lines.iter().map(|line| line.text.as_str()).collect();
    let definitions = LinkDefinitions::collect(&texts);
    let split = doc_section.split(doc_lines, &definitions, |title| {
        SubsectionKind::resembling(title).is_some()
    });
    let preamble = &split.preamble;
    let first_content = preamble
        .first_content
        .map(|first_content| first_content.position)
        .or_else(|| {
            split
                .subsections
                .first()
                .map(|subsection| subsection.header)
        });
    let shape = if !split.subsections.is_empty() {
        SectionShape::Subsections
    } else if !preamble.prose.is_empty() || !preamble.bullets.is_empty() {
        SectionShape::NoSubsections {
            is_contract_sentence: preamble.prose == [IMPLEMENTATIONS_SENTENCE]
                && preamble.bullets.is_empty(),
        }
    } else {
        SectionShape::Empty
    };
    let mut reader = SectionReader {
        definitions: &definitions,
        section: ErrorsSection {
            header: doc_section.header,
            level: doc_section.level,
            shape,
            first_content,
            preamble_prose: preamble.prose.clone(),
            subsections: Vec::new(),
            direct_bullets: Vec::new(),
            builder_bullets: Vec::new(),
            call_bullets: Vec::new(),
            format_findings: doc_section
                .duplicate_headers
                .iter()
                .map(|position| FormatFinding {
                    kind: FormatFindingKind::DuplicateSection,
                    position: *position,
                })
                .collect(),
        },
    };
    for bullet in &preamble.bullets {
        reader.push_finding(FormatFindingKind::BulletOutsideSubsection, bullet.position);
    }
    match shape {
        SectionShape::Subsections => {
            let subsections = &split.subsections;
            let mut index = 0;
            while let Some(subsection) = subsections.get(index) {
                let mut end = index + 1;
                if SubsectionKind::resembling(&subsection.title)
                    == Some(SubsectionKind::ForwardedFromValues)
                {
                    while subsections.get(end).is_some_and(|nested| {
                        nested.level > subsection.level
                            && SubsectionKind::of_title(&nested.title).is_none()
                    }) {
                        end += 1;
                    }
                }
                reader.read_subsection(subsection, doc_section.level, end > index + 1);
                index = end;
            }
        }
        SectionShape::NoSubsections { .. } | SectionShape::Empty => {}
    }
    Some(reader.section)
}

/// Finds an ATX header titled `Errors:` or `Errors :`, which a docstring without an `# Errors`
/// section may have meant as one.
///
/// # Returns
///
/// The header's section, or [`None`] if the docstring has an `# Errors` section or no such header.
pub fn misspelled_header(doc_lines: &[DocLine]) -> Option<DocSection> {
    if section::find(doc_lines, "Errors").is_some() {
        return None;
    }
    section::find(doc_lines, "Errors:").or_else(|| section::find(doc_lines, "Errors :"))
}

/// # Returns
///
/// An `as` clause with `as_targets` as written, such as ``, as [`E::A`] or [`E::B`]``, or nothing
/// if [`None`].
pub fn quoted_as_clause(as_targets: Option<&[SymbolPath]>) -> String {
    as_targets.map_or_default(|targets| {
        let links: Vec<String> = targets
            .iter()
            .map(|target| format!("[`{target}`]"))
            .collect();
        format!("{AS_CLAUSE}{}", links.join(" or "))
    })
}

/// The condition markers that may follow a direct error's head.
const CONDITION_MARKERS: [&str; 4] = [" if ", " when ", " for ", " unless "];

/// The wording that follows the reference of a `Forwarded from calls` bullet.
const CALL_WORDING: &str = "'s errors";

/// The start of an `as` clause after a head or after [`CALL_WORDING`].
const AS_CLAUSE: &str = ", as ";

/// The placeholder that an `as` clause may hold instead of a linked target.
const AS_PLACEHOLDER: &str = "[..]";

/// The separators between the heads of a bullet that names several errors or functions.
const HEAD_SEPARATORS: [&str; 5] = [", or ", ", and ", " or ", " and ", ", "];

/// The parsed `as` clause of a bullet.
struct AsClause {
    /// The linked targets.
    targets: Vec<SymbolPath>,

    /// Whether some target isn't a linked path.
    has_unlinked_target: bool,

    /// The byte offset just past the clause.
    end: usize,
}

/// Reads the subsections of an `# Errors` section into the section.
///
/// # Type Parameters
///
/// * `'definitions` - The lifetime of the docstring's link reference definitions.
struct SectionReader<'definitions> {
    definitions: &'definitions LinkDefinitions,
    section: ErrorsSection,
}

impl SectionReader<'_> {
    /// Reads one subsection of a section whose header is at `section_level`:
    ///
    /// * A title that is none of the three gets a format finding. If it resembles one, it is read
    ///   as that one. Otherwise its content is ignored.
    /// * A header that isn't one level below the section's gets a format finding.
    /// * A kind that comes after a later kind, or for the second time, gets a format finding. The
    ///   content of a second subsection of a kind is read as part of the kind.
    /// * A `Returned directly` or `Forwarded from calls` subsection without a top-level bullet, and
    ///   a `Forwarded from values` subsection without content, get a format finding. The deeper
    ///   headers in `Forwarded from values`, which `has_nested_headers` tells of, are content.
    /// * The top-level bullets of `Returned directly` are read by [`Self::read_direct_bullet`], and
    ///   those of `Forwarded from calls` by [`Self::read_call_bullets`].
    /// * The prose of every subsection, and all the content of `Forwarded from values`, aren't
    ///   read.
    fn read_subsection(
        &mut self,
        subsection: &section::Subsection,
        section_level: usize,
        has_nested_headers: bool,
    ) {
        let exact_kind = SubsectionKind::of_title(&subsection.title);
        let Some(kind) = exact_kind.or_else(|| SubsectionKind::resembling(&subsection.title))
        else {
            self.push_finding(
                FormatFindingKind::UnknownSubsection {
                    title: subsection.title.clone(),
                    suggestion: None,
                },
                subsection.header,
            );
            return;
        };
        if exact_kind.is_none() {
            self.push_finding(
                FormatFindingKind::UnknownSubsection {
                    title: subsection.title.clone(),
                    suggestion: Some(kind),
                },
                subsection.header,
            );
        }
        if subsection.level != section_level + 1 {
            self.push_finding(
                FormatFindingKind::SubsectionLevel {
                    kind,
                    level: subsection.level,
                },
                subsection.header,
            );
        }
        let seen_kinds: Vec<SubsectionKind> = self
            .section
            .subsections
            .iter()
            .map(|header| header.kind)
            .collect();
        if seen_kinds.contains(&kind) {
            self.push_finding(
                FormatFindingKind::DuplicateSubsection { kind },
                subsection.header,
            );
        } else if seen_kinds.iter().any(|seen_kind| *seen_kind > kind) {
            self.push_finding(
                FormatFindingKind::SubsectionOrder { kind },
                subsection.header,
            );
        }
        self.section.subsections.push(SubsectionHeader {
            kind,
            position: subsection.header,
        });
        let content = &subsection.content;
        let is_empty = match kind {
            SubsectionKind::ForwardedFromValues => {
                content.first_content.is_none() && !has_nested_headers
            }
            SubsectionKind::ReturnedDirectly | SubsectionKind::ForwardedFromCalls => {
                content.bullets.is_empty()
            }
        };
        if is_empty {
            self.push_finding(
                FormatFindingKind::EmptySubsection { kind },
                subsection.header,
            );
        }
        match kind {
            SubsectionKind::ReturnedDirectly => {
                for bullet in &content.bullets {
                    self.read_direct_bullet(bullet, BulletStatus::Placed);
                }
            }
            SubsectionKind::ForwardedFromCalls => self.read_call_bullets(content),
            SubsectionKind::ForwardedFromValues => {}
        }
    }

    /// Reads the top-level bullets of a `Forwarded from calls` subsection, as
    /// [`Self::read_call_bullet`] describes. A well-formed bullet without `as` that comes after one
    /// with `as` gets a format finding.
    fn read_call_bullets(&mut self, content: &SectionContent) {
        let mut has_as_bullet = false;
        for bullet in &content.bullets {
            let num_call_bullets = self.section.call_bullets.len();
            self.read_call_bullet(bullet, BulletStatus::Placed);
            let Some(call_bullet) = self.section.call_bullets.get(num_call_bullets) else {
                continue;
            };
            if call_bullet.status != BulletStatus::Placed {
                continue;
            }
            if call_bullet.as_targets.is_some() {
                has_as_bullet = true;
            } else if has_as_bullet {
                self.push_finding(FormatFindingKind::CallBulletOrder, bullet.position);
            }
        }
    }

    /// Reads a bullet written under `Returned directly`, with `status` if it is well formed:
    ///
    /// * A bullet that starts with a link or a one-segment code span followed by a possessive `'`
    ///   documents a call, as ``[`f`]'s errors.`` and `` `tx`'s errors. `` do. It is read by
    ///   [`Self::read_call_bullet`] and is misplaced.
    /// * Any other bullet that doesn't start with a link to a path gets a format finding.
    /// * Several heads joined by `or`, `and` or commas get a format finding, and document each
    ///   head.
    /// * A head followed by `returned from` documents an error that a callable builds, as
    ///   [`Self::read_builder_bullet`] reads it.
    /// * Otherwise the link is the head, optionally followed by an `as` clause. What follows is
    ///   free text, which isn't read, nor are the sub-bullets.
    fn read_direct_bullet(&mut self, bullet: &Bullet, status: BulletStatus) {
        let text = bullet.text.as_str();
        let references = links::references(text, self.definitions);
        let is_possessive =
            path_at(&references, 0, true).is_some() && text[references[0].end..].starts_with('\'');
        if is_possessive {
            let call_status = if status == BulletStatus::Placed {
                BulletStatus::Misplaced
            } else {
                status
            };
            self.read_call_bullet(bullet, call_status);
            return;
        }
        let Some(head) = path_at(&references, 0, false) else {
            self.push_finding(FormatFindingKind::UnlinkedHead, bullet.position);
            return;
        };
        let head_end = references[0].end;
        let heads = joined_paths(text, &references, false);
        if heads.len() > 1 {
            self.push_finding(
                FormatFindingKind::MultipleHeads {
                    heads: heads
                        .iter()
                        .map(|written_head| written_head.path.clone())
                        .collect(),
                },
                bullet.position,
            );
            for head in heads {
                self.push_direct(head, None, BulletStatus::Malformed, bullet);
            }
            return;
        }
        if let Some(builder_start) = returned_from_end(text, head_end) {
            self.read_builder_bullet(bullet, &references, head, builder_start, status);
            return;
        }
        let as_clause = as_clause(text, &references, head_end);
        let status = self.as_clause_status(as_clause.as_ref(), status, bullet);
        self.push_direct(head, as_clause.map(|clause| clause.targets), status, bullet);
    }

    /// Reads a bullet written under `Returned directly` whose `head` is followed by
    /// `returned from`, with `status` if it is well formed. The `references` are those of the
    /// bullet's text, and the callable starts at byte offset `builder_start`:
    ///
    /// * A callable that is neither a link to a path nor a one-segment code span gets a format
    ///   finding, and the head documents what it names, as a malformed direct bullet.
    /// * Otherwise the callable is the builder, optionally followed by an `as` clause. What follows
    ///   is free text, which isn't read, nor are the sub-bullets.
    fn read_builder_bullet(
        &mut self,
        bullet: &Bullet,
        references: &[Reference],
        head: WrittenPath,
        builder_start: usize,
        status: BulletStatus,
    ) {
        let builder_reference = references
            .iter()
            .find(|reference| reference.start == builder_start);
        let (Some(builder), Some(builder_reference)) =
            (path_at(references, builder_start, true), builder_reference)
        else {
            self.push_finding(FormatFindingKind::UnnamedBuilder, bullet.position);
            self.push_direct(head, None, BulletStatus::Malformed, bullet);
            return;
        };
        let as_clause = as_clause(&bullet.text, references, builder_reference.end);
        let status = self.as_clause_status(as_clause.as_ref(), status, bullet);
        self.section.builder_bullets.push(BuilderBullet {
            head: head.path,
            is_rooted: head.is_rooted,
            builder: builder.path,
            is_builder_rooted: builder.is_rooted,
            is_code_span: builder_reference.kind == ReferenceKind::BareCode,
            as_targets: as_clause.map(|clause| clause.targets),
            status,
            position: bullet.position,
        });
    }

    /// # Returns
    ///
    /// The status of `bullet`, whose `as` clause is `as_clause`, if it has one, and whose status is
    /// `status` otherwise: malformed if the clause names a target that isn't a linked path, which
    /// gets a format finding.
    fn as_clause_status(
        &mut self,
        as_clause: Option<&AsClause>,
        status: BulletStatus,
        bullet: &Bullet,
    ) -> BulletStatus {
        if as_clause.is_some_and(|clause| clause.has_unlinked_target) {
            self.push_finding(FormatFindingKind::UnlinkedAsTarget, bullet.position);
            BulletStatus::Malformed
        } else {
            status
        }
    }

    /// Reads a bullet written under `Forwarded from calls`, with `status` if it is well formed:
    ///
    /// * A bullet that starts with neither a link to a path nor a one-segment code span gets a
    ///   format finding.
    /// * Several functions joined by `or`, `and` or commas get a format finding, and are each
    ///   documented.
    /// * A link followed by a condition marker, a `:`, an `as` clause, `returned from` or nothing
    ///   documents an error returned directly. It is read by [`Self::read_direct_bullet`] and is
    ///   misplaced.
    /// * The reference must be followed by `'s errors`, optionally by an `as` clause, and then by
    ///   nothing, a `.` or free text after a comma, which isn't read, nor are the sub-bullets.
    ///   Otherwise the bullet gets a format finding, and documents the function it names.
    /// * A linked function whose last segment is in upper camel case is a type, which gets a format
    ///   finding.
    fn read_call_bullet(&mut self, bullet: &Bullet, status: BulletStatus) {
        let text = bullet.text.as_str();
        let references = links::references(text, self.definitions);
        let Some(callee) = path_at(&references, 0, true) else {
            let code_names = references
                .iter()
                .filter(|reference| reference.kind == ReferenceKind::BareCode)
                .filter_map(|reference| SymbolPath::parse(&reference.path_text))
                .filter(|path| path.len() == 1)
                .map(|path| path.last().to_owned())
                .collect();
            self.push_finding(
                FormatFindingKind::UnnamedCall { code_names },
                bullet.position,
            );
            return;
        };
        let is_link = references[0].kind == ReferenceKind::Link;
        let callee_end = references[0].end;
        let rest = &text[callee_end..];
        let callees = joined_paths(text, &references, true);
        if callees.len() > 1 {
            self.push_finding(
                FormatFindingKind::MultipleCallees {
                    callees: callees
                        .iter()
                        .map(|written_callee| written_callee.path.clone())
                        .collect(),
                },
                bullet.position,
            );
            for callee in callees {
                self.push_call(callee, !is_link, None, BulletStatus::Malformed, bullet);
            }
            return;
        }
        let Some(after_wording) = rest.strip_prefix(CALL_WORDING) else {
            let is_variant = is_link
                && (rest.is_empty()
                    || rest == "."
                    || rest.trim_end() == ":"
                    || rest.starts_with(AS_CLAUSE)
                    || returned_from_end(text, callee_end).is_some()
                    || CONDITION_MARKERS
                        .iter()
                        .any(|marker| rest.starts_with(marker)));
            if is_variant {
                let direct_status = if status == BulletStatus::Placed {
                    BulletStatus::Misplaced
                } else {
                    status
                };
                self.read_direct_bullet(bullet, direct_status);
            } else {
                self.push_malformed_call(callee, !is_link, bullet);
            }
            return;
        };
        let wording_end = callee_end + CALL_WORDING.len();
        let as_clause = as_clause(text, &references, wording_end);
        let tail_start = as_clause.as_ref().map_or(wording_end, |clause| clause.end);
        let tail = &text[tail_start..];
        let is_word_end = !after_wording.starts_with(|character: char| character.is_alphanumeric());
        if !is_word_end || !(tail.is_empty() || tail == "." || tail.starts_with(", ")) {
            self.push_malformed_call(callee, !is_link, bullet);
            return;
        }
        let names_type = is_link && is_upper_camel_case(callee.path.last());
        if names_type {
            self.push_finding(
                FormatFindingKind::ForwardNamesType {
                    path: callee.path.clone(),
                },
                bullet.position,
            );
        }
        let has_unlinked_target = as_clause
            .as_ref()
            .is_some_and(|clause| clause.has_unlinked_target);
        if has_unlinked_target {
            self.push_finding(FormatFindingKind::UnlinkedAsTarget, bullet.position);
        }
        let status = if names_type || has_unlinked_target {
            BulletStatus::Malformed
        } else {
            status
        };
        self.push_call(
            callee,
            !is_link,
            as_clause.map(|clause| clause.targets),
            status,
            bullet,
        );
    }

    /// Records a format finding for a `Forwarded from calls` bullet that names `callee`, in a code
    /// span if `is_code_span` is set, with another wording, and the call it documents.
    fn push_malformed_call(&mut self, callee: WrittenPath, is_code_span: bool, bullet: &Bullet) {
        self.push_finding(
            FormatFindingKind::MalformedCallBullet {
                callee: CalleeReference {
                    path: callee.path.clone(),
                    is_code_span,
                },
            },
            bullet.position,
        );
        self.push_call(callee, is_code_span, None, BulletStatus::Malformed, bullet);
    }

    /// Records a direct bullet `bullet` with `head`, `as_targets` and `status`.
    fn push_direct(
        &mut self,
        head: WrittenPath,
        as_targets: Option<Vec<SymbolPath>>,
        status: BulletStatus,
        bullet: &Bullet,
    ) {
        self.section.direct_bullets.push(DirectBullet {
            head: head.path,
            is_rooted: head.is_rooted,
            as_targets,
            status,
            position: bullet.position,
        });
    }

    /// Records a call bullet `bullet` with `callee`, in a code span if `is_code_span` is set,
    /// `as_targets` and `status`.
    fn push_call(
        &mut self,
        callee: WrittenPath,
        is_code_span: bool,
        as_targets: Option<Vec<SymbolPath>>,
        status: BulletStatus,
        bullet: &Bullet,
    ) {
        self.section.call_bullets.push(CallBullet {
            callee: callee.path,
            is_rooted: callee.is_rooted,
            is_code_span,
            as_targets,
            status,
            position: bullet.position,
        });
    }

    /// Records a format finding of `kind` at `position`.
    fn push_finding(&mut self, kind: FormatFindingKind, position: Position) {
        self.section
            .format_findings
            .push(FormatFinding { kind, position });
    }
}

/// # Returns
///
/// The path of the reference that starts at byte offset `start` of the text `references` were found
/// in: a link to a path, or also a one-segment bare code span if `allows_code` is set. It is
/// [`None`] if there is no such reference.
fn path_at(references: &[Reference], start: usize, allows_code: bool) -> Option<WrittenPath> {
    let reference = references
        .iter()
        .find(|reference| reference.start == start)?;
    let written_path = WrittenPath::parse(&reference.path_text)?;
    match reference.kind {
        ReferenceKind::Link => Some(written_path),
        ReferenceKind::BareCode => {
            (allows_code && written_path.path.len() == 1).then_some(written_path)
        }
    }
}

/// # Returns
///
/// The byte offset in `text` of what follows the `returned from` phrase that starts at byte offset
/// `start`, and the whitespace after the phrase, or [`None`] if no such phrase starts there. The
/// phrase is the words `returned` and `from`, each after whitespace, and followed by whitespace or
/// by the end of `text`.
fn returned_from_end(text: &str, start: usize) -> Option<usize> {
    let mut rest = text.get(start..)?;
    for word in ["returned", "from"] {
        let trimmed = rest.trim_start();
        if trimmed.len() == rest.len() {
            return None;
        }
        rest = trimmed.strip_prefix(word)?;
        if rest.starts_with(|character: char| !character.is_whitespace()) {
            return None;
        }
    }
    Some(text.len() - rest.trim_start().len())
}

/// # Returns
///
/// The paths of the references that start `text`, one after another joined by [`HEAD_SEPARATORS`],
/// up to an `as` clause: links, or also one-segment code spans if `allows_code` is set.
fn joined_paths(text: &str, references: &[Reference], allows_code: bool) -> Vec<WrittenPath> {
    let mut paths = Vec::new();
    let mut start = 0;
    while let Some(path) = path_at(references, start, allows_code) {
        paths.push(path);
        let Some(reference) = references.iter().find(|reference| reference.start == start) else {
            break;
        };
        let rest = &text[reference.end..];
        if rest.starts_with(AS_CLAUSE) {
            break;
        }
        let Some(separator) = HEAD_SEPARATORS
            .into_iter()
            .find(|separator| rest.starts_with(separator))
        else {
            break;
        };
        start = reference.end + separator.len();
    }
    paths
}

/// Parses the `as` clause that may start at byte offset `start` of `text`: `, as ` followed by
/// targets joined by ` or `, each a link or the placeholder `[..]`. The clause must start with
/// `, as [`, so that free text such as ", as described below" isn't read as one.
///
/// # Returns
///
/// The clause, or [`None`] if there is none at `start`.
fn as_clause(text: &str, references: &[Reference], start: usize) -> Option<AsClause> {
    let after = text.get(start..)?.strip_prefix(AS_CLAUSE)?;
    if !after.starts_with('[') {
        return None;
    }
    let mut clause = AsClause {
        targets: Vec::new(),
        has_unlinked_target: false,
        end: start + AS_CLAUSE.len(),
    };
    loop {
        let rest = &text[clause.end..];
        if rest.starts_with(AS_PLACEHOLDER) {
            clause.has_unlinked_target = true;
            clause.end += AS_PLACEHOLDER.len();
        } else if let Some(reference) = references.iter().find(|reference| {
            reference.start == clause.end && reference.kind == ReferenceKind::Link
        }) {
            match SymbolPath::parse(&reference.path_text) {
                Some(path) => clause.targets.push(path),
                None => clause.has_unlinked_target = true,
            }
            clause.end = reference.end;
        } else {
            clause.has_unlinked_target = true;
            break;
        }
        if text[clause.end..].starts_with(" or ") {
            clause.end += " or ".len();
        } else {
            break;
        }
    }
    Some(clause)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_lines(text: &str) -> Vec<DocLine> {
        text.lines()
            .enumerate()
            .map(|(index, line)| DocLine {
                text: line.to_owned(),
                position: Position {
                    line: index + 1,
                    column: 1,
                },
            })
            .collect()
    }

    /// # Returns
    ///
    /// The `# Errors` section of the docstring `text`, parsed.
    ///
    /// # Panics
    ///
    /// Panics if `text` has no `# Errors` section.
    fn section(text: &str) -> ErrorsSection {
        parse(&doc_lines(text)).expect("an errors section")
    }

    /// # Returns
    ///
    /// `text` parsed as a symbol path.
    ///
    /// # Panics
    ///
    /// Panics if `text` isn't a valid path.
    fn path(text: &str) -> SymbolPath {
        SymbolPath::parse(text).expect("valid path")
    }

    /// # Returns
    ///
    /// A linked callee reference to `text`, parsed as [`path`] parses it.
    fn link(text: &str) -> CalleeReference {
        CalleeReference {
            path: path(text),
            is_code_span: false,
        }
    }

    /// # Returns
    ///
    /// Each of `texts` parsed as a symbol path, as [`path`] parses it.
    fn paths(texts: &[&str]) -> Vec<SymbolPath> {
        texts.iter().map(|text| path(text)).collect()
    }

    /// # Returns
    ///
    /// The `# Errors` section with `bullets` under the subsection titled `title`.
    fn under(title: &str, bullets: &[&str]) -> String {
        let bullets: Vec<String> = bullets.iter().map(|bullet| format!("* {bullet}")).collect();
        format!("# Errors\n\n## {title}\n\n{}\n", bullets.join("\n"))
    }

    /// # Returns
    ///
    /// For each direct bullet of `section`, a tuple containing:
    ///
    /// * The bullet's head.
    /// * The targets of its `as` clause, if it has one.
    fn direct_heads(section: &ErrorsSection) -> Vec<(String, Option<Vec<SymbolPath>>)> {
        section
            .direct_bullets
            .iter()
            .map(|bullet| (bullet.head.to_string(), bullet.as_targets.clone()))
            .collect()
    }

    /// # Returns
    ///
    /// For each call bullet of `section`, a tuple containing:
    ///
    /// * The bullet's callee.
    /// * The targets of its `as` clause, if it has one.
    fn call_callees(section: &ErrorsSection) -> Vec<(String, Option<Vec<SymbolPath>>)> {
        section
            .call_bullets
            .iter()
            .map(|bullet| (bullet.callee.to_string(), bullet.as_targets.clone()))
            .collect()
    }

    /// # Returns
    ///
    /// For each format finding of `section`, a tuple containing:
    ///
    /// * The finding's kind.
    /// * The line of its position.
    fn finding_kinds(section: &ErrorsSection) -> Vec<(FormatFindingKind, usize)> {
        section
            .format_findings
            .iter()
            .map(|finding| (finding.kind.clone(), finding.position.line))
            .collect()
    }

    #[test]
    fn subsections_parse_in_order() {
        let text = "# Errors\n\n## Returned directly\n\n* [`E::A`] if a.\n* [`E::B`] if:\n  * \
                    b.\n\n## Forwarded from calls\n\n* [`load`]'s errors.\n* [`store`]'s errors, \
                    as [`E::C`].\n\n## Forwarded from values\n\n* The cursor's errors.";
        let section = section(text);
        assert_eq!(section.shape, SectionShape::Subsections);
        assert_eq!(
            direct_heads(&section),
            [("E::A".to_owned(), None), ("E::B".to_owned(), None)]
        );
        assert_eq!(
            call_callees(&section),
            [
                ("load".to_owned(), None),
                ("store".to_owned(), Some(paths(&["E::C"])))
            ]
        );
        let kinds: Vec<SubsectionKind> = section
            .subsections
            .iter()
            .map(|header| header.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                SubsectionKind::ReturnedDirectly,
                SubsectionKind::ForwardedFromCalls,
                SubsectionKind::ForwardedFromValues
            ]
        );
        assert_eq!(section.format_findings, []);
    }

    #[test]
    fn forwarded_from_values_content_is_ignored() {
        let section = section(&under(
            FORWARDED_FROM_VALUES,
            &["Forwards garbage [`X`] if", "anything [`E::A`] if a."],
        ));
        assert_eq!(section.direct_bullets, []);
        assert_eq!(section.call_bullets, []);
        assert_eq!(section.format_findings, []);
        let nested = parse(&doc_lines(
            "# Errors\n\n## Forwarded from values\n\n### Forwarded From Calls\n\n* [`f`]'s \
             errors.\n\n### Forwarded from calls\n\n* [`g`]'s errors.",
        ))
        .expect("an errors section");
        assert_eq!(call_callees(&nested), [("g".to_owned(), None)]);
        assert_eq!(
            finding_kinds(&nested),
            [
                (
                    FormatFindingKind::SubsectionLevel {
                        kind: SubsectionKind::ForwardedFromCalls,
                        level: 3
                    },
                    9
                ),
                (
                    FormatFindingKind::SubsectionOrder {
                        kind: SubsectionKind::ForwardedFromCalls
                    },
                    9
                ),
            ]
        );
        let only_nested = parse(&doc_lines(
            "# Errors\n\n## Forwarded from values\n\n### Forwarded From Calls\n\n* [`f`]'s errors.",
        ))
        .expect("an errors section");
        assert_eq!(only_nested.call_bullets, []);
        assert_eq!(only_nested.format_findings, []);
    }

    #[test]
    fn returned_directly_bullets_parse_heads_conditions_and_as_clauses() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &[
                "[`E::A`] if a.",
                "[`E::B`] if:\n  * b; or\n  * c.",
                "[`E::C`] when x.",
                "[`E::D`] for any other error.",
                "[`X::V`], as [`E`], if c.",
                "[`Y::V`], as [`A`] or [`B`], if c.",
                "[`anyhow::Error`] if:\n  * [`f`] is unset.",
                "[`E::F`](crate::E::F) unless d.",
            ],
        ));
        assert_eq!(
            direct_heads(&section),
            [
                ("E::A".to_owned(), None),
                ("E::B".to_owned(), None),
                ("E::C".to_owned(), None),
                ("E::D".to_owned(), None),
                ("X::V".to_owned(), Some(paths(&["E"]))),
                ("Y::V".to_owned(), Some(paths(&["A", "B"]))),
                ("anyhow::Error".to_owned(), None),
                ("E::F".to_owned(), None),
            ]
        );
        assert!(
            section
                .direct_bullets
                .iter()
                .all(|bullet| bullet.status == BulletStatus::Placed)
        );
        assert_eq!(section.format_findings, []);
    }

    #[test]
    fn malformed_returned_directly_bullets_get_format_findings() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &[
                "The thing fails.",
                "[`A`] or [`B`] if c.",
                "Forwards [`f`]'s return values on failure.",
                "[`E::G`], as [..], if c.",
            ],
        ));
        assert_eq!(
            finding_kinds(&section),
            [
                (FormatFindingKind::UnlinkedHead, 5),
                (
                    FormatFindingKind::MultipleHeads {
                        heads: paths(&["A", "B"])
                    },
                    6
                ),
                (FormatFindingKind::UnlinkedHead, 7),
                (FormatFindingKind::UnlinkedAsTarget, 8),
            ]
        );
        assert_eq!(
            direct_heads(&section),
            [
                ("A".to_owned(), None),
                ("B".to_owned(), None),
                ("E::G".to_owned(), Some(Vec::new())),
            ]
        );
        assert!(
            section
                .direct_bullets
                .iter()
                .all(|bullet| bullet.status == BulletStatus::Malformed)
        );
        assert_eq!(section.call_bullets, []);
    }

    #[test]
    fn wordings_after_a_head_other_than_an_as_clause_are_free_text() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &[
                "[`Error`] converted from [`DbError::Corrupted`] if c.",
                "[`E::P`] wrapping [`P::X`] if c.",
                "[`Q::X`] (wrapped in [`E::Q`]) if c.",
            ],
        ));
        assert_eq!(section.format_findings, []);
        assert_eq!(
            direct_heads(&section),
            [
                ("Error".to_owned(), None),
                ("E::P".to_owned(), None),
                ("Q::X".to_owned(), None),
            ]
        );
        assert!(
            section
                .direct_bullets
                .iter()
                .all(|bullet| bullet.status == BulletStatus::Placed)
        );
    }

    #[test]
    fn possessive_bullets_under_returned_directly_are_misplaced_calls() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &["[`f`]'s errors.", "`tx`'s errors."],
        ));
        assert_eq!(section.direct_bullets, []);
        assert_eq!(
            call_callees(&section),
            [("f".to_owned(), None), ("tx".to_owned(), None)]
        );
        assert_eq!(
            section
                .call_bullets
                .iter()
                .map(|bullet| (bullet.status, bullet.is_code_span))
                .collect::<Vec<_>>(),
            [
                (BulletStatus::Misplaced, false),
                (BulletStatus::Misplaced, true)
            ]
        );
        assert_eq!(section.format_findings, []);
    }

    #[test]
    fn returned_from_clauses_parse_their_builder_and_as_clause() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &[
                "[`Error`] returned from `not_found` if the job doesn't exist.",
                "[`Error::NotFound`] returned from [`errors::not_found`] if `id` is zero.",
                "[`Status`] returned from [`crate::status::internal`], as [`Error`], if x.",
                "[`Inner`] returned\n  from `too_large`, as [`A`] or [`B`].",
                "[`E`] returned from [`make`](crate::errors::make)",
            ],
        ));
        assert_eq!(section.direct_bullets, []);
        assert_eq!(section.format_findings, []);
        assert_eq!(
            section
                .builder_bullets
                .iter()
                .map(|bullet| (
                    bullet.head.to_string(),
                    bullet.builder.to_string(),
                    bullet.is_code_span,
                    bullet.is_builder_rooted,
                    bullet.as_targets.clone(),
                    bullet.status
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "Error".to_owned(),
                    "not_found".to_owned(),
                    true,
                    false,
                    None,
                    BulletStatus::Placed
                ),
                (
                    "Error::NotFound".to_owned(),
                    "errors::not_found".to_owned(),
                    false,
                    false,
                    None,
                    BulletStatus::Placed
                ),
                (
                    "Status".to_owned(),
                    "status::internal".to_owned(),
                    false,
                    true,
                    Some(paths(&["Error"])),
                    BulletStatus::Placed
                ),
                (
                    "Inner".to_owned(),
                    "too_large".to_owned(),
                    true,
                    false,
                    Some(paths(&["A", "B"])),
                    BulletStatus::Placed
                ),
                (
                    "E".to_owned(),
                    "make".to_owned(),
                    false,
                    false,
                    None,
                    BulletStatus::Placed
                ),
            ]
        );
        assert_eq!(
            section
                .builder_bullets
                .iter()
                .map(BuilderBullet::quoted)
                .collect::<Vec<_>>(),
            [
                "[`Error`] returned from `not_found`",
                "[`Error::NotFound`] returned from [`errors::not_found`]",
                "[`Status`] returned from [`status::internal`], as [`Error`]",
                "[`Inner`] returned from `too_large`, as [`A`] or [`B`]",
                "[`E`] returned from [`make`]",
            ]
        );
    }

    #[test]
    fn returned_from_without_a_named_builder_gets_a_format_finding_and_keeps_its_head() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &[
                "[`Error`] returned from the callback if the job doesn't exist.",
                "[`Error`] returned from `errors::not_found` if x.",
                "[`Error`] returned from",
                "[`Error`] returned  from [`f`], as [..], if x.",
            ],
        ));
        assert_eq!(
            finding_kinds(&section),
            [
                (FormatFindingKind::UnnamedBuilder, 5),
                (FormatFindingKind::UnnamedBuilder, 6),
                (FormatFindingKind::UnnamedBuilder, 7),
                (FormatFindingKind::UnlinkedAsTarget, 8),
            ]
        );
        assert_eq!(
            direct_heads(&section),
            [
                ("Error".to_owned(), None),
                ("Error".to_owned(), None),
                ("Error".to_owned(), None),
            ]
        );
        assert!(
            section
                .direct_bullets
                .iter()
                .all(|bullet| bullet.status == BulletStatus::Malformed)
        );
        assert_eq!(
            section
                .builder_bullets
                .iter()
                .map(|bullet| (bullet.builder.to_string(), bullet.status))
                .collect::<Vec<_>>(),
            [("f".to_owned(), BulletStatus::Malformed)]
        );
    }

    #[test]
    fn returned_from_is_reserved_only_right_after_a_single_head() {
        let section = section(&under(
            RETURNED_DIRECTLY,
            &[
                "[`Error::Empty`] if returned from the cache without a value.",
                "[`Error`] returnedfrom `f` if x.",
                "[`Error`] returned fromage `f` if x.",
                "[`Error`], as [`Outer`], returned from `f` if x.",
                "[`A`] or [`B`] returned from `f` if x.",
            ],
        ));
        assert_eq!(section.builder_bullets, []);
        assert_eq!(
            direct_heads(&section),
            [
                ("Error::Empty".to_owned(), None),
                ("Error".to_owned(), None),
                ("Error".to_owned(), None),
                ("Error".to_owned(), Some(paths(&["Outer"]))),
                ("A".to_owned(), None),
                ("B".to_owned(), None),
            ]
        );
        assert_eq!(
            finding_kinds(&section),
            [(
                FormatFindingKind::MultipleHeads {
                    heads: paths(&["A", "B"])
                },
                9
            )]
        );
    }

    #[test]
    fn returned_from_bullets_under_forwarded_from_calls_are_misplaced() {
        let section = section(&under(
            FORWARDED_FROM_CALLS,
            &[
                "[`Error`] returned from `not_found` if the value is missing.",
                "[`Error`] returned from the callback.",
            ],
        ));
        assert_eq!(section.call_bullets, []);
        assert_eq!(
            section
                .builder_bullets
                .iter()
                .map(|bullet| (bullet.builder.to_string(), bullet.status))
                .collect::<Vec<_>>(),
            [("not_found".to_owned(), BulletStatus::Misplaced)]
        );
        assert_eq!(
            finding_kinds(&section),
            [(FormatFindingKind::UnnamedBuilder, 6)]
        );
        assert_eq!(
            section
                .direct_bullets
                .iter()
                .map(|bullet| bullet.status)
                .collect::<Vec<_>>(),
            [BulletStatus::Malformed]
        );
    }

    #[test]
    fn forwarded_from_calls_bullets_parse_callees_as_clauses_and_free_text() {
        let section = section(&under(
            FORWARDED_FROM_CALLS,
            &[
                "[`f`]'s errors.",
                "`tx`'s errors.",
                "[`g`]'s errors, except [`E::NotFound`], which it handles.",
                "[`h`]'s errors, when the dataset is missing.",
                "[`i`]'s errors, if:\n  * [`Ignored`] is set.",
                "[`j`]'s errors, as described below.",
                "[`k`]'s errors",
                "[`l`]'s errors, as [`E::V`].",
                "[`m`]'s errors, as [`E::A`] or [`E::B`].",
            ],
        ));
        assert_eq!(
            call_callees(&section),
            [
                ("f".to_owned(), None),
                ("tx".to_owned(), None),
                ("g".to_owned(), None),
                ("h".to_owned(), None),
                ("i".to_owned(), None),
                ("j".to_owned(), None),
                ("k".to_owned(), None),
                ("l".to_owned(), Some(paths(&["E::V"]))),
                ("m".to_owned(), Some(paths(&["E::A", "E::B"]))),
            ]
        );
        assert!(
            section
                .call_bullets
                .iter()
                .all(|bullet| bullet.status == BulletStatus::Placed)
        );
        assert_eq!(section.direct_bullets, []);
        assert_eq!(section.format_findings, []);
    }

    #[test]
    fn malformed_forwarded_from_calls_bullets_get_format_findings() {
        let section = section(&under(
            FORWARDED_FROM_CALLS,
            &[
                "Forwards [`f`]'s return values on failure.",
                "[`g`] fails.",
                "the S3 call's errors, from `decode`.",
                "[`a`] and [`b`]'s errors.",
                "[`tokio::task::JoinHandle`]'s errors.",
                "[`c`]'s errors, as [`E::C`].",
                "[`d`]'s errors.",
                "[`e`]'s errors, as [..].",
                "[`h`]'s return values on failure.",
                "[`E::V`] if c.",
            ],
        ));
        assert_eq!(
            finding_kinds(&section),
            [
                (
                    FormatFindingKind::UnnamedCall {
                        code_names: Vec::new()
                    },
                    5
                ),
                (
                    FormatFindingKind::MalformedCallBullet { callee: link("g") },
                    6
                ),
                (
                    FormatFindingKind::UnnamedCall {
                        code_names: vec!["decode".to_owned()]
                    },
                    7
                ),
                (
                    FormatFindingKind::MultipleCallees {
                        callees: paths(&["a", "b"])
                    },
                    8
                ),
                (
                    FormatFindingKind::ForwardNamesType {
                        path: path("tokio::task::JoinHandle")
                    },
                    9
                ),
                (FormatFindingKind::CallBulletOrder, 11),
                (FormatFindingKind::UnlinkedAsTarget, 12),
                (
                    FormatFindingKind::MalformedCallBullet { callee: link("h") },
                    13
                ),
            ]
        );
        assert_eq!(direct_heads(&section), [("E::V".to_owned(), None)]);
        assert_eq!(section.direct_bullets[0].status, BulletStatus::Misplaced);
    }

    #[test]
    fn callee_references_in_format_findings_keep_their_code_span() {
        let section = section(&under(
            FORWARDED_FROM_CALLS,
            &["Forwards `tx`'s return values on failure.", "`rx`' errors."],
        ));
        let code_span = |text: &str| CalleeReference {
            path: path(text),
            is_code_span: true,
        };
        assert_eq!(
            finding_kinds(&section),
            [
                (
                    FormatFindingKind::UnnamedCall {
                        code_names: vec!["tx".to_owned()]
                    },
                    5
                ),
                (
                    FormatFindingKind::MalformedCallBullet {
                        callee: code_span("rx")
                    },
                    6
                ),
            ]
        );
        assert_eq!(code_span("tx").quoted(), "`tx`");
        assert_eq!(link("load").quoted(), "[`load`]");
    }

    #[test]
    fn sections_are_shaped_by_their_subsections_and_content() {
        let intro = section("# Errors\n\nReturns an error if:\n\n* [`E::A`] if a.");
        assert_eq!(
            intro.shape,
            SectionShape::NoSubsections {
                is_contract_sentence: false
            }
        );
        assert_eq!(
            finding_kinds(&intro),
            [(FormatFindingKind::BulletOutsideSubsection, 5)]
        );
        assert_eq!(intro.preamble_prose, ["Returns an error if:"]);
        assert_eq!(intro.direct_bullets, []);
        let bullets_only = section("# Errors\n\n* Forwards [`f`]'s return values on failure.");
        assert_eq!(
            finding_kinds(&bullets_only),
            [(FormatFindingKind::BulletOutsideSubsection, 3)]
        );
        assert_eq!(bullets_only.call_bullets, []);
        assert_eq!(
            section("# Errors\n\nNever fails.").shape,
            SectionShape::NoSubsections {
                is_contract_sentence: false
            }
        );
        assert_eq!(
            section(&format!("# Errors\n\n{IMPLEMENTATIONS_SENTENCE}")).shape,
            SectionShape::NoSubsections {
                is_contract_sentence: true
            }
        );
        assert_eq!(
            section(&format!(
                "# Errors\n\n{IMPLEMENTATIONS_SENTENCE}\n\n* [`E::A`] if a."
            ))
            .shape,
            SectionShape::NoSubsections {
                is_contract_sentence: false
            }
        );
        let empty = section("# Errors\n\n# Panics\n\nNever.");
        assert_eq!(empty.shape, SectionShape::Empty);
        assert_eq!(empty.first_content, None);
    }

    #[test]
    fn subsection_layout_problems_get_format_findings() {
        let kind_findings = |text: &str| finding_kinds(&section(text));
        assert_eq!(
            kind_findings(
                "# Errors\n\n## Forwarded from calls\n\n* [`f`]'s errors.\n\n## Returned \
                 directly\n\n* [`E::A`] if a."
            ),
            [(
                FormatFindingKind::SubsectionOrder {
                    kind: SubsectionKind::ReturnedDirectly
                },
                7
            )]
        );
        let duplicate = section(
            "# Errors\n\n## Forwarded from calls\n\n* [`f`]'s errors.\n\n## Forwarded from \
             calls\n\n* [`g`]'s errors.",
        );
        assert_eq!(
            finding_kinds(&duplicate),
            [(
                FormatFindingKind::DuplicateSubsection {
                    kind: SubsectionKind::ForwardedFromCalls
                },
                7
            )]
        );
        assert_eq!(call_callees(&duplicate).len(), 2);
        let resembling = section("# Errors\n\n## Returned Directly:\n\n* [`E::A`] if a.");
        assert_eq!(
            finding_kinds(&resembling),
            [(
                FormatFindingKind::UnknownSubsection {
                    title: "Returned Directly:".to_owned(),
                    suggestion: Some(SubsectionKind::ReturnedDirectly)
                },
                3
            )]
        );
        assert_eq!(direct_heads(&resembling), [("E::A".to_owned(), None)]);
        let unknown = section("# Errors\n\n## Errors from calls\n\n* [`f`]'s errors.");
        assert_eq!(unknown.shape, SectionShape::Subsections);
        assert_eq!(
            finding_kinds(&unknown),
            [(
                FormatFindingKind::UnknownSubsection {
                    title: "Errors from calls".to_owned(),
                    suggestion: None
                },
                3
            )]
        );
        assert_eq!(unknown.call_bullets, []);
        assert_eq!(
            kind_findings("# Errors\n\n## Returned directly\n\nNone.\n\n## Forwarded from values"),
            [
                (
                    FormatFindingKind::EmptySubsection {
                        kind: SubsectionKind::ReturnedDirectly
                    },
                    3
                ),
                (
                    FormatFindingKind::EmptySubsection {
                        kind: SubsectionKind::ForwardedFromValues
                    },
                    7
                ),
            ]
        );
        assert_eq!(
            kind_findings(
                "# Errors\n\nReturns an error if:\n\n* [`E::B`] if b.\n\n## Returned \
                 directly\n\n* [`E::A`] if a."
            ),
            [(FormatFindingKind::BulletOutsideSubsection, 5)]
        );
        assert_eq!(
            kind_findings(
                "# Errors\n\nPreamble prose.\n\n## Returned directly\n\n* [`E::A`] if a.\n\n# \
                 Errors\n\nMore."
            ),
            [(FormatFindingKind::DuplicateSection, 9)]
        );
    }

    #[test]
    fn subsection_headers_at_another_level_are_still_read() {
        let deeper = section("# Errors\n\n### Returned directly\n\n* [`E::A`] if a.");
        assert_eq!(
            finding_kinds(&deeper),
            [(
                FormatFindingKind::SubsectionLevel {
                    kind: SubsectionKind::ReturnedDirectly,
                    level: 3
                },
                3
            )]
        );
        assert_eq!(direct_heads(&deeper), [("E::A".to_owned(), None)]);
        let same_level = section(
            "# Errors\n\n# Returned directly\n\n* [`E::A`] if a.\n\n# Forwarded from calls\n\n* \
             [`f`]'s errors.\n\n# Panics\n\nNever.",
        );
        assert_eq!(same_level.shape, SectionShape::Subsections);
        assert_eq!(finding_kinds(&same_level).len(), 2);
        assert_eq!(direct_heads(&same_level), [("E::A".to_owned(), None)]);
        assert_eq!(call_callees(&same_level), [("f".to_owned(), None)]);
        let stream_items = section(
            "## Errors\n\n### Returned directly\n\n* [`E::A`] if a.\n\n#### Details\n\n* [`E::B`] \
             if b.",
        );
        assert_eq!(stream_items.format_findings, []);
        assert_eq!(
            direct_heads(&stream_items),
            [("E::A".to_owned(), None), ("E::B".to_owned(), None)]
        );
    }

    #[test]
    fn headers_in_fences_are_no_subsections() {
        let text = "# Errors\n\n## Returned directly\n\n* [`E::A`] if a.\n\n```\n## Forwarded \
                    from calls\n* [`f`]'s errors.\n```";
        let section = section(text);
        assert_eq!(section.subsections.len(), 1);
        assert_eq!(section.call_bullets, []);
    }

    #[test]
    fn misspelled_headers_are_found_only_without_an_errors_section() {
        let found = |text: &str| {
            misspelled_header(&doc_lines(text))
                .map(|doc_section| (doc_section.header, doc_section.level))
        };
        assert_eq!(
            found("Does.\n\n# Errors:\n\n* [`E::A`] if a."),
            Some((Position { line: 3, column: 1 }, 1))
        );
        assert_eq!(
            found("Does.\n\n## Errors :\n\n* [`E::A`] if a."),
            Some((Position { line: 3, column: 1 }, 2))
        );
        assert_eq!(found("# Errors\n\nA.\n\n# Errors:\n\nB."), None);
    }
}
