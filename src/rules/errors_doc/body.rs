//! The body scanner: walks a fn body to find the errors it returns directly, the calls whose errors
//! it forwards, and the error sites whose source it can't name.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;

use proc_macro2::TokenTree;
use syn::spanned::Spanned;
use syn::visit::Visit;

use crate::diagnostic::Position;
use crate::rules::errors_doc::file_index::ExitCollector;
use crate::rules::errors_doc::file_index::FileIndex;
use crate::rules::errors_doc::file_index::HelperFn;
use crate::rules::errors_doc::file_index::HelperKind;
use crate::rules::errors_doc::file_index::closure_outcome_leaves;
use crate::rules::errors_doc::items::CallableOutput;
use crate::rules::errors_doc::items::FnItem;
use crate::rules::errors_doc::known_apis;
use crate::rules::errors_doc::macros;
use crate::rules::errors_doc::macros::MacroKind;
use crate::rules::errors_doc::pass_through;
use crate::rules::errors_doc::pass_through::OutcomeLeaf;
use crate::rules::errors_doc::pass_through::PassThrough;
use crate::syntax::blocks;
use crate::syntax::expr_text;
use crate::syntax::patterns;
use crate::syntax::span;
use crate::syntax::symbol_path::SymbolPath;
use crate::syntax::symbol_path::is_rooted_syn_path;
use crate::syntax::symbol_path::is_upper_camel_case;
use crate::syntax::types::DeclaredReturn;
use crate::syntax::types::declared_return;
use crate::syntax::types::peel_type_parens;

/// What a fn body says about the errors that leave it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BodyFacts {
    /// The errors the body must document, in source order.
    pub obligations: Vec<Obligation>,

    /// Whether an error built in place as a literal or a message, such as `Err("closed")`, which
    /// has no error to document, leaves the fn outside the scopes that
    /// [`BodyScanner::literal_error_nesting`] counts.
    pub has_literal_error: bool,

    /// The error sites whose source the scan can't name, such as a `?` on a variable, at every
    /// depth of the body, in source order with one site per position.
    pub opaque_sites: Vec<OpaqueSite>,

    /// Every path, method name and macro identifier the body mentions, including inside closures,
    /// other than the paths in [`Self::data_mentions`].
    pub mentions: HashSet<SymbolPath>,

    /// The paths that the body writes as data of a constructor, in the value of an argument or a
    /// field of a variant, a constructor call or a struct literal, including inside closures, in
    /// source order, one per position, as [`BodyScanner::record_constructor_data`] finds them.
    pub data_mentions: Vec<DataMention>,

    /// The callees whose errors leave a closure or an async block of the body, which would be
    /// obligations if they left the fn, the callees of possibly recursive calls, which trait impl
    /// methods may forward, the fn paths called by the calls in [`Self::fn_path_binding_calls`],
    /// and the callable parameters that the body hands to a spawn fn by name.
    pub nested_callees: HashSet<CalleePath>,

    /// The builders of the errors that leave a closure or an async block of the body, which would
    /// be `ReturnedFrom` obligations if they left the fn.
    pub nested_builders: HashSet<CalleePath>,

    /// The names that the body binds closures to with `let`, which are never callees.
    pub closure_names: HashSet<String>,

    /// The calls of a `let` binding of a fn path, such as `fetch(self, a)` after
    /// `let fetch = Self::load;`, at every depth of the body, in source order. The scan doesn't
    /// follow such a binding to the fn it binds.
    pub fn_path_binding_calls: Vec<FnPathBindingCall>,
}

impl BodyFacts {
    /// # Returns
    ///
    /// Whether the body has no error source: no obligation, no literal error, no opaque site at the
    /// fn's own depth, and no call of a `let` binding of a fn path.
    pub fn is_infallible(&self) -> bool {
        self.obligations.is_empty()
            && !self.has_literal_error
            && !self.has_own_depth_opaque_site()
            && self.fn_path_binding_calls.is_empty()
    }

    /// # Returns
    ///
    /// Whether some opaque site is at the fn's own depth: the body and the scopes it runs directly,
    /// such as the closures it runs in place, the `let` closures it calls by name in a return
    /// position, the async blocks it awaits directly, the closures it passes to a call in a return
    /// position and what a traced spawned task runs.
    pub fn has_own_depth_opaque_site(&self) -> bool {
        self.opaque_sites
            .iter()
            .any(|opaque_site| opaque_site.nested_scope.is_none())
    }
}

/// A path that the body writes as data of a constructor, such as `Inner::X` in
/// `Outer::V(Inner::X)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataMention {
    /// The path, spelled as [`BodyFacts::mentions`] would hold it if it weren't data.
    pub path: SymbolPath,

    /// The primary spellings of the constructors whose data holds the path, outermost first, never
    /// empty, such as `Outer::V` and `Mid::W` for `Inner::X` in `Outer::V(Mid::W(Inner::X))`.
    pub constructors: Vec<SymbolPath>,
}

/// An error site whose source the scan can't name, such as `res?` on a variable or `Err(e)` of a
/// value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpaqueSite {
    /// The position of the site's `?`, or of the start of the expression whose value is returned.
    pub position: Position,

    /// What the site forwards or returns, for messages, such as "`res?` forwards an item of
    /// `cursor`, bound from `store.open()`".
    pub description: String,

    /// The innermost nested scope the site is in, or [`None`] at the fn's own depth: the body and
    /// the scopes it runs directly, as [`BodyFacts::has_own_depth_opaque_site`] lists them.
    pub nested_scope: Option<NestedScopeKind>,
}

/// A call of a `let` binding of a fn path, which the scan doesn't follow to the fn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnPathBindingCall {
    /// The position of the binding's name in the call.
    pub position: Position,

    /// The binding's name, such as `fetch`.
    pub name: String,

    /// The fn path that the binding binds, as written, such as `Self::load`.
    pub path: String,
}

/// The kinds of nested scopes, whose `?` and `return` don't leave the fn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestedScopeKind {
    Closure,
    AsyncBlock,
    TryBlock,

    /// The body of a generator macro such as `stream!`.
    Generator,
}

impl NestedScopeKind {
    /// # Returns
    ///
    /// The scope's name for messages, with an article, such as "a closure".
    pub const fn description(self) -> &'static str {
        match self {
            Self::Closure => "a closure",
            Self::AsyncBlock => "an async block",
            Self::TryBlock => "a `try` block",
            Self::Generator => "a `stream!` or `try_stream!` body",
        }
    }
}

/// One error the body must document, and where it leaves the fn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Obligation {
    pub kind: ObligationKind,
    pub position: Position,

    /// Whether the obligation is of a call that is the value of a closure passed to a call, with a
    /// return type that the scan can't resolve, as [`BodyScanner::record_forward`] describes, so
    /// the closure may declare its return type in place of a bullet for the call. A call that is
    /// also an obligation of the same kind elsewhere isn't.
    pub(super) is_unresolved_closure_value: bool,
}

/// The kinds of [`Obligation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObligationKind {
    /// The body constructs `error`, or a task it awaits fails with it, and returns it, converted or
    /// mapped as `mapping` tells. A `mapping` is never [`Mapping::Context`]: a context outside an
    /// `anyhow` fn maps the error into `anyhow::Error`, and one inside leaves it as it is.
    Direct { error: Spellings, mapping: Mapping },

    /// The body propagates `callee`'s error, mapped as `mapping` tells.
    Forward {
        callee: CalleeSpellings,
        mapping: Mapping,
    },

    /// The body maps `callee`'s error into `errors`, so either may be documented.
    Either {
        callee: CalleeSpellings,
        errors: Vec<Spellings>,
    },

    /// The body maps `callee`'s error with a mapper the scan can't resolve, which `mapper`
    /// describes for messages.
    EitherUnknown {
        callee: CalleeSpellings,
        mapper: String,
    },

    /// The body returns an error that `helper` builds, which the scan can't resolve. The helper
    /// can't fail, so only a bullet for an error of `error_type`, or for any error if the type is
    /// unknown, documents it.
    HelperError {
        helper: Spellings,
        error_type: Option<SymbolPath>,
    },

    /// The body returns an error that `builder` builds, a callable whose body the scan can't read,
    /// as [`BodyScanner::unread_builder`] finds it, mapped as `mapping` tells. Only a bullet that
    /// names the builder documents it, with a head of `error_type`, or any head if the type is
    /// unknown.
    ReturnedFrom {
        builder: CalleePath,
        error_type: Option<SymbolPath>,
        mapping: Mapping,
    },
}

impl ObligationKind {
    /// # Returns
    ///
    /// The errors of a `Direct` (one) or an `Either` (the mapped ones), and none otherwise.
    pub fn errors(&self) -> &[Spellings] {
        match self {
            Self::Direct { error, .. } => std::slice::from_ref(error),
            Self::Either { errors, .. } => errors,
            Self::Forward { .. }
            | Self::EitherUnknown { .. }
            | Self::HelperError { .. }
            | Self::ReturnedFrom { .. } => &[],
        }
    }

    /// # Returns
    ///
    /// The errors that the fn builds for the obligation: the error of a `Direct` and the errors it
    /// is mapped [`Mapping::Into`], the errors of an `Either`, and the errors that a `Direct` or a
    /// `Forward` mapped [`Mapping::Several`] ways builds.
    pub fn built_errors(&self) -> impl Iterator<Item = &Spellings> {
        let mapped_errors: &[Spellings] = match self {
            Self::Direct {
                mapping: Mapping::Into { errors } | Mapping::Several { built: errors, .. },
                ..
            }
            | Self::Forward {
                mapping: Mapping::Several { built: errors, .. },
                ..
            } => errors,
            _ => &[],
        };
        self.errors().iter().chain(mapped_errors)
    }

    /// # Returns
    ///
    /// The callee of any kind but a `Direct`, a `HelperError` or a `ReturnedFrom`, or [`None`] for
    /// those, whose helpers and builders can't fail.
    pub(super) const fn callee(&self) -> Option<&CalleeSpellings> {
        match self {
            Self::Forward { callee, .. }
            | Self::Either { callee, .. }
            | Self::EitherUnknown { callee, .. } => Some(callee),
            Self::Direct { .. } | Self::HelperError { .. } | Self::ReturnedFrom { .. } => None,
        }
    }

    /// # Returns
    ///
    /// The errors that the fn maps a callee's error into: the errors of an `Either`, and the errors
    /// that a `Forward` mapped [`Mapping::Several`] ways builds. Any other obligation has none.
    pub(super) fn mapped_errors(&self) -> &[Spellings] {
        match self {
            Self::Either { errors, .. }
            | Self::Forward {
                mapping: Mapping::Several { built: errors, .. },
                ..
            } => errors,
            _ => &[],
        }
    }

    /// # Returns
    ///
    /// Whether the mapping of this call obligation has more than one target: a `Forward` mapped in
    /// [`Mapping::Several`] ways, or a mapping into errors that name more than one target.
    pub(super) fn has_several_targets(&self) -> bool {
        match self {
            Self::Forward {
                mapping: Mapping::Several { .. },
                ..
            } => true,
            Self::Forward {
                mapping: Mapping::Into { errors },
                ..
            }
            | Self::Either { errors, .. } => mapped_targets(errors).len() > 1,
            Self::Forward { .. }
            | Self::EitherUnknown { .. }
            | Self::Direct { .. }
            | Self::HelperError { .. }
            | Self::ReturnedFrom { .. } => false,
        }
    }

    /// # Returns
    ///
    /// The ways in which this call obligation maps its callee's errors on their way out of the fn,
    /// as [`Mapping::ways`] words them, for the messages of a callee whose errors leave in more
    /// than one way.
    pub(super) fn ways(&self) -> Vec<String> {
        match self {
            Self::Forward { mapping, .. } => mapping.ways(),
            Self::Either { errors, .. } => mapped_ways(errors),
            Self::EitherUnknown { mapper, .. } => vec![format!("mapped with {mapper}")],
            Self::Direct { .. } | Self::HelperError { .. } | Self::ReturnedFrom { .. } => {
                vec!["returned directly".to_owned()]
            }
        }
    }

    /// # Returns
    ///
    /// `self` with its error mapped anew: a callee's error as a `Forward` mapped as
    /// `callee_mapping` tells, and a `Direct` or a `ReturnedFrom` error mapped as `direct_mapping`
    /// tells. A `HelperError` is left as it is.
    fn remapped(self, callee_mapping: Mapping, direct_mapping: Mapping) -> Self {
        match self {
            Self::Forward { callee, .. }
            | Self::Either { callee, .. }
            | Self::EitherUnknown { callee, .. } => Self::Forward {
                callee,
                mapping: callee_mapping,
            },
            Self::Direct { error, .. } => Self::Direct {
                error,
                mapping: direct_mapping,
            },
            Self::ReturnedFrom {
                builder,
                error_type,
                ..
            } => Self::ReturnedFrom {
                builder,
                error_type,
                mapping: direct_mapping,
            },
            Self::HelperError { .. } => self,
        }
    }
}

/// How an error is changed on its way out of the fn, which the `as` clause of the bullet that
/// documents it names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Mapping {
    /// The error leaves as it is, up to an implicit `From` conversion of a `?`.
    Unchanged,

    /// The error is converted explicitly, such as with `.into()` or `.map_err(X::from)`, into
    /// `target`, or into a type that the scan can't name if `target` is [`None`].
    Converted { target: Option<SymbolPath> },

    /// The error is wrapped in an `anyhow::Error` with `.context(..)`, `.with_context(..)` or
    /// `anyhow!(..)`.
    Context,

    /// The error is mapped explicitly into `errors`, such as the join error of
    /// `handle.await.map_err(Error::TaskJoin)`. Only a `Direct` error is mapped so: a callee's
    /// error mapped into errors is an `Either`.
    Into { errors: Vec<Spellings> },

    /// The error is mapped explicitly by a mapper with more than one target, as
    /// [`ErrorSet::target_count`] counts them, such as `|e| if c { Error::A } else { Error::B }`:
    /// into the errors of `built`, and also into errors that the scan can't name, such as the error
    /// passed on or converted, if `has_unnamed` is set.
    Several {
        built: Vec<Spellings>,
        has_unnamed: bool,
    },
}

impl Mapping {
    /// # Returns
    ///
    /// The ways in which this mapping maps an error, for messages, such as "unmapped" or
    /// ``"mapped into [`Error::Io`]"``: one for each error that it maps into, and "mapped another
    /// way" for the errors of a mapping in [`Mapping::Several`] ways that the scan can't name.
    pub(super) fn ways(&self) -> Vec<String> {
        match self {
            Self::Unchanged => vec!["unmapped".to_owned()],
            Self::Context => vec![format!("wrapped in an [`{}`]", SymbolPath::anyhow_error())],
            Self::Converted {
                target: Some(target),
            } => vec![format!("converted into [`{target}`]")],
            Self::Converted { target: None } => {
                vec!["converted into an error type that `errors-doc` can't name".to_owned()]
            }
            Self::Into { errors } => mapped_ways(errors),
            Self::Several { built, has_unnamed } => {
                let mut ways = mapped_ways(built);
                if *has_unnamed {
                    ways.push("mapped another way".to_owned());
                }
                ways
            }
        }
    }
}

/// The paths that may document one error or callee.
///
/// * A variant, also one built around other values, such as
///   `CacheError::Internal(InternalError::X)`, is spelled as itself.
/// * A constructor call `T::new_thing(..)` is spelled `T` and `T::NewThing`.
/// * A method at the end of a builder chain, such as `find(..).with_options(..)`, is spelled as the
///   last method first and the earlier calls of the chain after it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Spellings {
    paths: Vec<SymbolPath>,

    /// The type of the error value, such as `ProtocolError` for
    /// `ProtocolError::MalformedFrame(..)`, if the expression that built it names it.
    error_type: Option<SymbolPath>,

    /// The primary spelling from before a `From` conversion of the file respelled the error, such
    /// as `DbError::Corrupted` for `DbError::Corrupted.into()` respelled as `Error::Db`, if one
    /// did.
    converted_from: Option<SymbolPath>,
}

impl Spellings {
    /// # Returns
    ///
    /// The path that messages use.
    pub fn primary(&self) -> &SymbolPath {
        &self.paths[0]
    }

    /// # Returns
    ///
    /// Every spelling, the primary one first.
    pub fn paths(&self) -> &[SymbolPath] {
        &self.paths
    }

    /// # Returns
    ///
    /// The primary spelling of the error before a `From` conversion of the file respelled it, if
    /// one did.
    pub const fn converted_from(&self) -> Option<&SymbolPath> {
        self.converted_from.as_ref()
    }

    /// Factory function.
    ///
    /// # Returns
    ///
    /// The spellings of an error value of `error_type`, holding only `primary`.
    fn of_error(primary: SymbolPath, error_type: Option<SymbolPath>) -> Self {
        Self {
            paths: vec![primary],
            error_type,
            converted_from: None,
        }
    }

    /// Adds `alternative` as a further spelling, unless it is already one.
    fn push(&mut self, alternative: SymbolPath) {
        if !self.paths.contains(&alternative) {
            self.paths.push(alternative);
        }
    }
}

/// How a call names its callee, which decides how a bullet's path is matched with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallForm {
    /// A call written as a path, such as `Storage::load(..)`, `load(..)` or `Self::load(..)`, a
    /// macro, a fn path that a `let` binds, or a method of a query builder qualified by the
    /// builder's type, such as `QueryAs::fetch_all`.
    Path,

    /// A path whose first segment is a type parameter in scope, such as `T::new(..)` or
    /// `C::Codec::decode(..)`, or a qualified-self path without a trait, such as `<T>::f(..)`.
    Generic,

    /// A method call on a receiver other than `self`, such as `self.store.load(..)`, or an earlier
    /// method of a chain.
    Method,

    /// A method call on `self` of a method that the file doesn't define for the fn's own type, such
    /// as one reached through `Deref` or a trait of another file.
    SelfMethod,

    /// A method call on `self` of a method that the file defines for the fn's own type.
    OwnMethod,

    /// A call of a callable parameter or of a local binding.
    Local,
}

/// One spelling of a callee: its path, how the call names it, and whether the path is rooted.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CalleePath {
    /// The path, normalized as [`SymbolPath::from_syn_path`] and the fn's scope normalize it. A
    /// method call's path is the method's name, unless the scan qualifies it.
    pub path: SymbolPath,

    pub form: CallForm,

    /// Whether the path as written starts with `::`, `crate` or `super`.
    pub is_rooted: bool,
}

impl CalleePath {
    /// # Returns
    ///
    /// The callee as messages name it: `Self::name` for a method call on `self`, and the path
    /// otherwise.
    pub fn display(&self) -> String {
        match self.form {
            CallForm::OwnMethod | CallForm::SelfMethod => format!("Self::{}", self.path.last()),
            CallForm::Path | CallForm::Generic | CallForm::Method | CallForm::Local => {
                self.path.to_string()
            }
        }
    }

    /// # Returns
    ///
    /// The path that a bullet for the callee is suggested with: `<type>::name` for a method call on
    /// another receiver, whose type the scan can't name, and [`Self::display`] otherwise.
    pub fn suggested(&self) -> String {
        match self.form {
            CallForm::Method => format!("<type>::{}", self.path.last()),
            CallForm::Path
            | CallForm::Generic
            | CallForm::SelfMethod
            | CallForm::OwnMethod
            | CallForm::Local => self.display(),
        }
    }
}

/// The spellings that may document one callee. A method at the end of a builder chain, such as
/// `find(..).with_options(..)`, is spelled as the last method first and the earlier calls of the
/// chain after it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CalleeSpellings {
    paths: Vec<CalleePath>,
}

impl CalleeSpellings {
    /// # Returns
    ///
    /// The spelling that messages use.
    pub fn primary(&self) -> &CalleePath {
        &self.paths[0]
    }

    /// # Returns
    ///
    /// Every spelling, the primary one first.
    pub fn paths(&self) -> &[CalleePath] {
        &self.paths
    }

    /// Factory function.
    ///
    /// # Returns
    ///
    /// The spellings holding only `primary`.
    fn new(primary: CalleePath) -> Self {
        Self {
            paths: vec![primary],
        }
    }

    /// Adds `alternative` as a further spelling, unless it is already one.
    fn push(&mut self, alternative: CalleePath) {
        if !self.paths.contains(&alternative) {
            self.paths.push(alternative);
        }
    }

    /// # Returns
    ///
    /// The paths of the spellings, as the spellings of a helper that builds an error.
    fn into_spellings(self) -> Spellings {
        let mut paths: Vec<SymbolPath> = Vec::new();
        for callee_path in self.paths {
            if !paths.contains(&callee_path.path) {
                paths.push(callee_path.path);
            }
        }
        Spellings {
            paths,
            error_type: None,
            converted_from: None,
        }
    }
}

/// Scans the body of `fn_item`. A recursive call of the fn forwards nothing. An obligation of a
/// call that is the value of a closure loses its [`Obligation::is_unresolved_closure_value`] if an
/// obligation of the same kind isn't such a value.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
///
/// # Returns
///
/// The facts of the fn's body. Paths are normalized with the fn's scope, and helpers are resolved
/// through `file_index`.
pub fn scan<'ast>(fn_item: &FnItem<'ast>, file_index: &FileIndex<'ast>) -> BodyFacts {
    let mut body_scanner = BodyScanner {
        fn_item,
        file_index,
        nested_scopes: Vec::new(),
        literal_error_nesting: 0,
        closure_bindings: HashMap::new(),
        fn_path_bindings: HashMap::new(),
        error_bindings: HashMap::new(),
        helper_error_bindings: HashMap::new(),
        unread_builder_bindings: HashMap::new(),
        call_bindings: HashMap::new(),
        spawned_bindings: HashMap::new(),
        scope_result_bindings: HashMap::new(),
        operator_bindings: HashSet::new(),
        sink_bindings: HashSet::new(),
        builder_bindings: HashMap::new(),
        in_place_bindings: HashSet::new(),
        in_place_let_sites: HashMap::new(),
        in_place_lets: HashSet::new(),
        value_origins: HashMap::new(),
        closure_contexts: HashMap::new(),
        forwarded_sites: HashSet::new(),
        err_binding_calls: HashMap::new(),
        in_place_return_site: None,
        binding_mapping: Mapping::Unchanged,
        scope_index: fn_item.block.map_or_else(HashMap::new, ScopeIndexer::index),
        exit_adaptor: BoundAdaptor::None,
        exit_anchor: None,
        unwrapping: HashSet::new(),
        unwrapped_let_closures: HashSet::new(),
        let_closure_call_positions: HashSet::new(),
        unwrapped_value_site: None,
        unwrapped_closure_can_annotate: false,
        opaque_sites: BTreeMap::new(),
        try_operand_texts: HashMap::new(),
        in_place_try_exit_origins: HashMap::new(),
        block_replaced_bindings: Vec::new(),
        fn_path_binding_calls: BTreeMap::new(),
        data_constructors: HashMap::new(),
        data_mentions: BTreeMap::new(),
        facts: BodyFacts::default(),
    };
    if let Some(block) = fn_item.block {
        body_scanner.visit_block(block);
        body_scanner.classify_block_value(block, Site::Tail);
    }
    let mut facts = body_scanner.facts;
    let also_exit_indices: Vec<usize> = facts
        .obligations
        .iter()
        .enumerate()
        .filter(|(_, obligation)| {
            obligation.is_unresolved_closure_value
                && facts.obligations.iter().any(|other| {
                    !other.is_unresolved_closure_value && other.kind == obligation.kind
                })
        })
        .map(|(index, _)| index)
        .collect();
    for index in also_exit_indices {
        facts.obligations[index].is_unresolved_closure_value = false;
    }
    facts.opaque_sites = body_scanner
        .opaque_sites
        .into_values()
        .map(|recorded_site| recorded_site.opaque_site)
        .collect();
    facts.fn_path_binding_calls = body_scanner.fn_path_binding_calls.into_values().collect();
    facts.data_mentions = body_scanner.data_mentions.into_values().collect();
    facts
}

/// # Returns
///
/// The spellings of each target that a mapper maps errors into, as [`Spellings::paths`] gives them,
/// once each.
pub(super) fn mapped_targets(errors: &[Spellings]) -> Vec<Vec<SymbolPath>> {
    let mut targets: Vec<Vec<SymbolPath>> = Vec::new();
    for error in errors {
        let target = error.paths().to_vec();
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// # Returns
///
/// The primary spelling of each target that a mapper maps errors into, as [`mapped_targets`] gives
/// them.
pub(super) fn mapped_primaries(errors: &[Spellings]) -> Vec<SymbolPath> {
    mapped_targets(errors)
        .into_iter()
        .filter_map(|target| target.into_iter().next())
        .collect()
}

/// The origin that messages give a value whose source the scan can't trace.
const UNTRACED_ORIGIN: &str = "an error whose source can't be traced";

/// The errors an error expression can evaluate to.
#[derive(Debug, Clone, Default)]
struct ErrorSet {
    errors: Vec<Spellings>,

    /// Whether some branch calls a helper or mapper that can't be resolved.
    has_unknown: bool,

    /// Whether some branch is a value the scan can't name as an error, such as a variable.
    has_value: bool,

    /// Whether some branch is a literal or a message built in place, which has no error to
    /// document.
    has_literal: bool,
}

impl ErrorSet {
    /// # Returns
    ///
    /// The set of an unresolved helper or mapper.
    const fn unknown() -> Self {
        Self {
            errors: Vec::new(),
            has_unknown: true,
            has_value: false,
            has_literal: false,
        }
    }

    /// # Returns
    ///
    /// The set of a value the scan can't name as an error, such as a variable.
    const fn value() -> Self {
        Self {
            errors: Vec::new(),
            has_unknown: false,
            has_value: true,
            has_literal: false,
        }
    }

    /// # Returns
    ///
    /// The set of a literal or a message built in place.
    const fn literal() -> Self {
        Self {
            errors: Vec::new(),
            has_unknown: false,
            has_value: false,
            has_literal: true,
        }
    }

    /// # Returns
    ///
    /// The set holding only `error`.
    fn single(error: Spellings) -> Self {
        Self {
            errors: vec![error],
            has_unknown: false,
            has_value: false,
            has_literal: false,
        }
    }

    /// Adds the errors of `other` that aren't in `self` yet, and its unknown, value and literal
    /// branches.
    fn union(&mut self, other: Self) {
        for error in other.errors {
            if !self.errors.contains(&error) {
                self.errors.push(error);
            }
        }
        self.has_unknown |= other.has_unknown;
        self.has_value |= other.has_value;
        self.has_literal |= other.has_literal;
    }

    /// # Returns
    ///
    /// Whether every branch is an error the set names, and there is at least one.
    const fn is_built(&self) -> bool {
        !self.errors.is_empty() && !self.has_unknown && !self.has_value && !self.has_literal
    }

    /// # Returns
    ///
    /// Whether some branch is unknown, a value or a literal, which the set can't name as an error.
    const fn has_unnamed(&self) -> bool {
        self.has_unknown || self.has_value || self.has_literal
    }

    /// # Returns
    ///
    /// The number of targets of a mapper whose outcomes the set holds: one for each error, and one
    /// for all the branches that the set can't name together, as [`Self::has_unnamed`] tells.
    fn target_count(&self) -> usize {
        self.errors.len() + usize::from(self.has_unnamed())
    }

    /// # Returns
    ///
    /// The errors, or [`None`] if there are none or some branch is unknown.
    fn into_resolved_errors(self) -> Option<Vec<Spellings>> {
        (!self.has_unknown && !self.errors.is_empty()).then_some(self.errors)
    }

    /// # Returns
    ///
    /// The mapper whose outcomes the set holds: in [`HelperMode::Mapper`], one with more than one
    /// target, as [`Self::target_count`] counts them, maps in [`Mapper::Several`] ways. Otherwise,
    /// it builds the set's errors, or is [`None`] if they aren't resolved, as
    /// [`Self::into_resolved_errors`] decides.
    fn into_mapper(self, mode: HelperMode) -> Option<Mapper> {
        if mode == HelperMode::Mapper && self.target_count() > 1 {
            let has_unnamed = self.has_unnamed();
            return Some(Mapper::Several {
                built: self.errors,
                has_unnamed,
            });
        }
        self.into_resolved_errors()
            .map(|errors| Mapper::Errors { errors })
    }
}

/// A called function or method, as written in the body.
#[derive(Debug, Clone)]
struct Callee {
    spellings: CalleeSpellings,

    /// The position of the callee's last path segment or method name.
    position: Position,

    /// How certainly the call calls the scanned fn.
    recursion: Recursion,

    /// The positions of the closures and async blocks passed to the call that are part of the fn
    /// when the call's error leaves it, such as the closure of `retry(|| ..)`, as
    /// [`BodyScanner::unwrap_scope`] describes.
    passed_scopes: Vec<PassedScope>,

    /// What the declared return type of the called fn tells, as [`BodyScanner::path_return`] and
    /// [`BodyScanner::self_method_return`] find it, or no `Result` for a call of a variant or a
    /// tuple struct, as [`BodyScanner::path_callee`] decides.
    declared_return: DeclaredReturn,
}

/// A closure or async block passed to a call, as [`Callee::passed_scopes`] keeps it.
#[derive(Debug, Clone, Copy)]
struct PassedScope {
    /// The position of a closure's first `|` or of an async block's `async`.
    position: Position,

    /// Whether the scope is a `let` closure binding passed by name, such as the `attempt` of
    /// `retry(attempt)`.
    is_named: bool,
}

/// How certainly a call calls the scanned fn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recursion {
    /// The call calls another fn.
    No,

    /// The call calls the scanned fn, so it forwards nothing.
    Certain,

    /// The call may call the scanned fn or an inherent fn of the same name that another file
    /// declares, so its callee is a nested callee.
    Possible,
}

/// What the scan knows about a closure bound with `let name = |..| ..;`, or about a type's
/// constructor fn bound with `let name = Type::ctor;`, which is followed as the closure
/// `|..| Type::ctor(..)` is.
#[derive(Debug, Clone)]
struct ClosureBinding {
    /// What the binding binds.
    kind: ClosureBindingKind,

    /// The errors the closure's body evaluates to, with its parameters hiding outer bindings, when
    /// the closure is used as an error factory and all of them are built.
    error_set: ErrorSet,

    /// The errors the closure's body and its `return` values evaluate to, as
    /// [`BodyScanner::outcome_errors`] finds them with its parameters hiding outer bindings, when
    /// the closure is used as an error mapper.
    mapper_error_set: ErrorSet,

    /// The callee of the closure body's tail, which a call of the closure that isn't unwrapped, as
    /// [`BodyScanner::classify_let_closure_call`] describes, forwards.
    tail_callee: Option<Callee>,

    /// The callee of the closure body's tail as a future that the fn runs, which such a call
    /// forwards where the fn runs its value as a future, as in `c().await` after
    /// `let c = || load().boxed();`, where it is the callee of `load` rather than of `boxed`.
    future_tail_callee: Option<Callee>,
}

/// What a [`ClosureBinding`] binds.
#[derive(Debug, Clone)]
enum ClosureBindingKind {
    /// A closure.
    Closure {
        /// The position of the closure's first `|`, which identifies it.
        position: Position,

        /// The errors that the closure's value returns directly, such as `Error::A` for
        /// `|| Err(Error::A)`, which a call of the closure that isn't unwrapped returns, if there
        /// are some and all of them are known.
        value_errors: Option<Vec<Spellings>>,

        /// The explicit conversion that the closure's body is, as
        /// [`BodyScanner::explicit_conversion`] finds it, which a call of the closure as an error
        /// factory makes, such as the conversion of `|| Outer::from(Error::A)` into `Outer`.
        conversion: Option<Mapping>,
    },

    /// A type's constructor fn path, as [`BodyScanner::constructor_path_binding`] finds it.
    ConstructorPath,
}

/// A `let` closure that a call by name in a return position unwrapped, with how the errors that
/// leave it were mapped and converted, as [`BodyScanner::unwrapped_let_closures`] keeps it.
#[derive(Debug, PartialEq, Eq, Hash)]
struct LetClosureExit {
    /// The position of the closure's first `|`, which identifies it.
    position: Position,

    /// The [`BodyScanner::exit_adaptor`] in effect at the call.
    exit_adaptor: BoundAdaptor,

    /// The [`BodyScanner::binding_mapping`] in effect at the call.
    binding_mapping: Mapping,

    /// Whether the call is the operand of a `?`, which converts the closure's errors.
    converts: bool,

    /// Whether the call's value is a future that the fn runs, so the closure's value is too.
    is_future: bool,

    /// Whether the call's value leaves at [`BodyScanner::unwrapped_value_site`], where a plain
    /// value of the closure is no opaque site.
    is_unwrapped_value_site: bool,
}

/// What the scan knows about a fn path bound with `let name = path;`, such as
/// `let fetch = Self::load;`.
#[derive(Debug, Clone)]
struct FnPathBinding {
    /// The fn path, normalized with the fn's scope, as a callee.
    callee: CalleePath,

    /// The fn path as written, with its qualified self type and generic arguments, for messages.
    text: String,
}

/// An error that a helper the scan doesn't resolve builds, bound with `let name = <helper call>;`.
#[derive(Debug, Clone)]
struct HelperErrorBinding {
    helper: Spellings,

    /// The helper's error type, as [`BodyScanner::helper_error_type`] finds it.
    error_type: Option<SymbolPath>,
}

/// A name that a pattern binds, with the origin of its value for messages.
struct BoundName {
    name: String,
    origin: String,

    /// What the future runs whose result the name is bound to, such as the `r` of an `Ok(r)`
    /// pattern on a timeout, as [`BodyScanner::timed_out_result`] finds it.
    task_result: Option<TaskSource>,

    /// The call whose `Result` the name is bound to, such as the `r` of an `r => ..` arm of a
    /// `match` on a call, as [`BodyScanner::arm_bound_names`] finds it.
    call_binding: Option<CallBinding>,
}

/// The bindings of one name, as [`BodyScanner`] keeps them.
struct NameBindings {
    closure: Option<ClosureBinding>,
    fn_path: Option<FnPathBinding>,
    error: Option<ErrorSet>,
    helper_error: Option<HelperErrorBinding>,
    unread_builder: Option<CalleePath>,
    call: Option<CallBinding>,
    spawned: Option<SpawnedTask>,
    scope_result: Option<ScopeResult>,
    is_operator: bool,
    is_sink: bool,
    is_in_place: bool,
    builder: Option<&'static str>,
    value_origin: Option<String>,
    err_binding_call: Option<ErrBinding>,
}

/// What the call that a closure is passed to tells about the closure.
#[derive(Debug, Clone)]
struct ClosureContext {
    /// The origin of the values that the closure's parameters bind, for messages, such as "an item
    /// of `cursor`".
    param_origin: String,

    /// Whether the call needs the closure to return an `Option`, as `.filter_map(..)` does.
    returns_option: bool,

    /// Each binding of the closure's parameter, with the call whose error the method passes to the
    /// closure, as [`BodyScanner::err_param_bindings`] finds them.
    err_param_bindings: Vec<(String, CallBinding)>,
}

/// A nested scope around the node being visited.
#[derive(Debug, Clone, Copy)]
struct NestedScope {
    kind: NestedScopeKind,

    /// Whether the scope's value is an `Option`, so its `?` are no error sites.
    returns_option: bool,

    /// Whether the scope is a closure that declares a return type that isn't a `Result`, as
    /// [`BodyScanner::closure_declares_no_result`] decides, so its value and `return` values leave
    /// nothing.
    declares_no_result: bool,
}

impl NestedScope {
    /// The body of a generator macro such as `stream!`.
    const GENERATOR: Self = Self {
        kind: NestedScopeKind::Generator,
        returns_option: false,
        declares_no_result: false,
    };
}

/// Where the value of a `let` binding of an in-place scope leaves its scope, as
/// [`BodyScanner::binding_exit_site`] finds it.
#[derive(Debug, Clone, Copy)]
struct BindingExit {
    site: Site,

    /// Whether the binding is awaited on its way out, so that the scope's value is a future that
    /// the fn runs, as in `f.await?` after `let f = c();`.
    is_awaited: bool,
}

/// An expression without `.await`, parentheses and error adaptors, as
/// [`peel_awaited_error_adaptors`] peels them.
///
/// # Type Parameters
///
/// * `'expr` - The lifetime of the expression that the adaptors are peeled from.
#[derive(Clone, Copy)]
struct PeeledErrorAdaptors<'expr> {
    expr: &'expr syn::Expr,

    /// Whether a `.await` is peeled, so that [`Self::expr`] is a future that the fn awaits.
    is_awaited: bool,
}

/// An opaque site, with the depth of the nested scopes it was recorded in.
#[derive(Debug)]
struct RecordedSite {
    opaque_site: OpaqueSite,
    depth: usize,
}

/// How a `map_err` argument transforms an error.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Mapper {
    /// A closure returning its parameter, `|e| e`.
    Identity,

    /// `Into::into`, `From::from`, `X::from`, `Box::new`, or a closure returning its parameter
    /// converted, which converts into `target`, as [`BodyScanner::explicit_conversion`] finds it.
    Conversion { target: Option<SymbolPath> },

    /// A constructor or a resolved helper that builds `errors`.
    Errors { errors: Vec<Spellings> },

    /// A closure or a resolved helper with more than one target, as [`ErrorSet::target_count`]
    /// counts them, which builds `built`, and also passes on, converts or builds errors that the
    /// scan can't name if `has_unnamed` is set.
    Several {
        built: Vec<Spellings>,
        has_unnamed: bool,
    },

    /// A pass-through helper, as [`BodyScanner::pass_through_helper`] decides, that hands the error
    /// back unchanged or builds `built`.
    PassThrough { built: Vec<Spellings> },

    /// A mapper the scan can't resolve, with a `description` for messages.
    Unknown { description: String },
}

/// A call whose `Result` or error a name is bound to.
#[derive(Debug, Clone)]
struct CallBinding {
    callee: Callee,

    /// The error adaptor that maps the call's error before the name gets it, such as the
    /// `.map_err(..)` of `let r = load().map_err(Error::Io);`.
    adaptor: BoundAdaptor,

    /// The binding that a use of the name gets if it doesn't run the name as a future, when the
    /// name is bound to the call of a method that [`known_apis::FUTURE_WRAPPER_METHODS`] lists,
    /// such as `x.boxed()` in `let s = x.boxed();`, which isn't awaited. A same-named method that
    /// isn't a future wrapper is called then, so the binding is of that call. A call of a closure,
    /// such as `c()` of `let c = || x.boxed();`, gets one too, the binding of the closure's value
    /// as a call that isn't a future.
    unawaited: Option<Box<Self>>,
}

impl CallBinding {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// A binding of `callee` without an error adaptor.
    const fn unadapted(callee: Callee) -> Self {
        Self {
            callee,
            adaptor: BoundAdaptor::None,
            unawaited: None,
        }
    }

    /// # Returns
    ///
    /// Whether `self` and `other` bind the errors of the same callee, mapped by equal adaptors,
    /// where neither call is given a closure or an async block that is part of the fn, and the same
    /// holds for their bindings of a use that doesn't run them as futures.
    fn is_same_call(&self, other: &Self) -> bool {
        let is_same_unawaited = match (&self.unawaited, &other.unawaited) {
            (None, None) => true,
            (Some(unawaited), Some(other_unawaited)) => unawaited.is_same_call(other_unawaited),
            _ => false,
        };
        self.callee.spellings == other.callee.spellings
            && self.callee.passed_scopes.is_empty()
            && other.callee.passed_scopes.is_empty()
            && self.adaptor == other.adaptor
            && is_same_unawaited
    }

    /// # Returns
    ///
    /// The binding that a use of the name gets: [`Self::unawaited`] if `is_future` isn't set and
    /// there is one, or else `self` without it.
    fn resolve(self, is_future: bool) -> Self {
        match self.unawaited {
            Some(unawaited) if !is_future => *unawaited,
            _ => Self {
                unawaited: None,
                ..self
            },
        }
    }
}

/// The error adaptor of a bound call, the outermost one after peeling the pass-through adaptors.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum BoundAdaptor {
    /// No `.map_err(..)`, `.context(..)` or `.with_context(..)`: the error is bound unchanged.
    None,

    /// `.map_err(f)`, where `mapper` tells how `f` transforms the error.
    MapErr { mapper: Mapper },

    /// `.context(..)` or `.with_context(..)`, which wraps the error in an `anyhow::Error`.
    Context,
}

impl BoundAdaptor {
    /// Composes `self`, the adaptor of an enclosing unwrapped scope, with `inner`, the adaptor of a
    /// scope unwrapped inside it: an outer adaptor that builds errors, maps them in several ways,
    /// is unknown or adds a context replaces the inner one, and an outer conversion keeps an inner
    /// adaptor that maps the error itself.
    ///
    /// # Returns
    ///
    /// The composed adaptor.
    fn compose(&self, inner: Self) -> Self {
        let is_plain = |adaptor: &Self| {
            matches!(
                adaptor,
                Self::None
                    | Self::MapErr {
                        mapper: Mapper::Identity | Mapper::PassThrough { .. },
                    }
            )
        };
        match self {
            Self::Context
            | Self::MapErr {
                mapper: Mapper::Errors { .. } | Mapper::Several { .. } | Mapper::Unknown { .. },
            } => self.clone(),
            Self::MapErr {
                mapper: Mapper::Conversion { .. },
            } if is_plain(&inner) => self.clone(),
            Self::None | Self::MapErr { .. } => inner,
        }
    }
}

impl From<&Mapping> for BoundAdaptor {
    /// Builds the adaptor that maps an error as `mapping` tells.
    fn from(mapping: &Mapping) -> Self {
        match mapping {
            Mapping::Unchanged => Self::None,
            Mapping::Converted { target } => Self::MapErr {
                mapper: Mapper::Conversion {
                    target: target.clone(),
                },
            },
            Mapping::Context => Self::Context,
            Mapping::Into { errors } => Self::MapErr {
                mapper: Mapper::Errors {
                    errors: errors.clone(),
                },
            },
            Mapping::Several { built, has_unnamed } => Self::MapErr {
                mapper: Mapper::Several {
                    built: built.clone(),
                    has_unnamed: *has_unnamed,
                },
            },
        }
    }
}

/// Where a fallible expression leaves the fn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Site {
    /// The operand of a `?`.
    Try { question_position: Position },

    /// The fn's tail expression or a `return` value.
    Tail,
}

impl Site {
    /// # Returns
    ///
    /// The `?` position for a [`Site::Try`], or `fallback` for a [`Site::Tail`].
    const fn position_or(self, fallback: Position) -> Position {
        match self {
            Self::Try { question_position } => question_position,
            Self::Tail => fallback,
        }
    }

    /// # Returns
    ///
    /// Whether the site is the operand of a `?`.
    const fn is_try(self) -> bool {
        matches!(self, Self::Try { .. })
    }
}

/// The call whose error an `Err(binding)` pattern binds, as [`BodyScanner::err_binding_calls`]
/// keeps it.
#[derive(Debug, Clone)]
struct ErrBinding {
    call_binding: CallBinding,

    /// Whether the pattern is an `Err(binding)` arm of a `match` or an `if let` on the call, not a
    /// `let`-`else`, a binding of a `match`'s value or a closure parameter.
    is_arm: bool,
}

/// A task that `let name = spawn(..);` spawns, as [`BodyScanner::spawned_bindings`] keeps it.
#[derive(Debug, Clone)]
struct SpawnedTask {
    /// What the task runs, if the handle traces to a spawn call that [`spawn_task_arg`] traces.
    /// Assigning the handle another value ends that.
    task_source: Option<TaskSource>,
}

/// The result of a traced task that runs a closure or an async block of the body, bound with `let`,
/// as [`BodyScanner::scope_result_bindings`] keeps it.
#[derive(Debug)]
struct ScopeResult {
    /// The position of the closure's first `|` or of the async block's `async`.
    position: Position,

    /// The error adaptor that maps the scope's error before the name gets it, such as the
    /// `.map_err(..)` of `let r = handle.await.expect(..).map_err(f);`.
    adaptor: BoundAdaptor,
}

/// The binding that `let name = init;` keeps when `init` is a future wrapper around `name` itself,
/// as [`BodyScanner::rewrapped_binding`] finds it.
enum RewrappedBinding {
    /// The call that `name` is bound to, or the callable parameter `name`.
    Call(CallBinding),

    /// The task that `name` is a handle of.
    SpawnedTask(SpawnedTask),
}

/// What `let name = init;` binds `name` to when `init` calls a helper, as
/// [`BodyScanner::record_helper_binding`] records it.
enum HelperBinding {
    /// The error that an error-building helper builds.
    Error,

    /// The error that an error factory or any other helper may build, or a `Result` it may return.
    ErrorOrResult,
}

/// What a traced spawned task runs.
#[derive(Debug, Clone)]
enum TaskSource {
    /// A closure or an async block, identified by its position.
    Scope { position: Position },

    /// A call, or a future or a fn that names a callee, whose error is the task's error.
    Call { call_binding: CallBinding },

    /// Anything else, such as a field holding a future.
    Unknown,
}

/// How a task fails when its handle is awaited or joined, which names the head of its error.
#[derive(Debug, Clone, Copy)]
enum JoinFailure {
    /// The [`known_apis::JOIN_ERROR_HEAD`] of an awaited task.
    TaskJoin,

    /// The [`known_apis::THREAD_PANIC_HEAD`] of a joined thread.
    ThreadPanic,
}

impl JoinFailure {
    /// # Returns
    ///
    /// The head that documents the failure.
    ///
    /// # Panics
    ///
    /// Panics if the head isn't a valid path, which the constant heads rule out.
    fn head(self) -> SymbolPath {
        let head = match self {
            Self::TaskJoin => known_apis::JOIN_ERROR_HEAD,
            Self::ThreadPanic => known_apis::THREAD_PANIC_HEAD,
        };
        SymbolPath::parse(head).expect("join failure heads are valid paths")
    }
}

/// How a helper call that an error expression makes is resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelperMode {
    /// Not at all: the helper's errors are unknown.
    Off,

    /// As an error-building helper, which [`BodyScanner::builder_helper`] qualifies, such as
    /// `invalid(path)` in `Err(invalid(path))`, or as an error factory, a `let` closure whose value
    /// is an error, such as `too_large()` after `let too_large = || Error::TooLarge;`.
    Builder,

    /// As a mapper of an error it is given, whose outcomes are the errors it builds, such as the
    /// `to_error` of `.map_err(to_error)`.
    Mapper,
}

/// A pass-through helper, as [`BodyScanner::pass_through_helper`] qualifies it.
struct PassThroughHelper {
    /// The input index of the error parameter.
    param_index: usize,

    /// Whether the helper takes the error parameter only, so that it can be passed by name, as in
    /// `.map_err(name)`.
    takes_only_error: bool,

    /// The errors that the helper builds instead of passing its error on.
    built: Vec<Spellings>,
}

/// A closure or an async block of the fn's body, by reference.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
#[derive(Clone, Copy)]
enum ScopeRef<'ast> {
    Closure { closure: &'ast syn::ExprClosure },
    Async { expr_async: &'ast syn::ExprAsync },
}

/// Indexes the closures and async blocks of a fn's body by position, outside nested items and macro
/// bodies, for [`BodyScanner::scope_index`].
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
struct ScopeIndexer<'ast> {
    scopes: HashMap<Position, ScopeRef<'ast>>,
}

impl<'ast> ScopeIndexer<'ast> {
    /// # Returns
    ///
    /// The closures and async blocks of `block`, by the position of each closure's first `|` and of
    /// each async block's `async`.
    fn index(block: &'ast syn::Block) -> HashMap<Position, ScopeRef<'ast>> {
        let mut scope_indexer = Self {
            scopes: HashMap::new(),
        };
        scope_indexer.visit_block(block);
        scope_indexer.scopes
    }
}

impl<'ast> Visit<'ast> for ScopeIndexer<'ast> {
    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.scopes
            .insert(closure_position(closure), ScopeRef::Closure { closure });
        syn::visit::visit_expr_closure(self, closure);
    }

    fn visit_expr_async(&mut self, expr_async: &'ast syn::ExprAsync) {
        self.scopes
            .insert(async_position(expr_async), ScopeRef::Async { expr_async });
        syn::visit::visit_expr_async(self, expr_async);
    }

    fn visit_item(&mut self, _item: &'ast syn::Item) {}
}

/// The places that pass the binding of an `Err(binding)` pattern on, as [`forwarded_binding_sites`]
/// finds them.
///
/// # Type Parameters
///
/// * `'expr` - The lifetime of the expression that passes the binding on.
struct ForwardedBinding<'expr> {
    /// The positions of the `Err` calls and anyhow macros that pass the binding on.
    sites: Vec<Position>,

    passed: PassedBinding<'expr>,
}

/// How an `Err(..)` passes a binding on.
///
/// # Type Parameters
///
/// * `'expr` - The lifetime of the expression that passes the binding on.
enum PassedBinding<'expr> {
    /// As the argument `arg` of `Err(arg)`, such as `binding.into()`.
    Argument { arg: &'expr syn::Expr },

    /// In an anyhow context, as `Err(binding).context(..)` and `bail!(binding)` do.
    Context,
}

/// The `syn` visitor behind [`scan`].
///
/// # Type Parameters
///
/// * `'context` - The lifetime of the fn and the file index the scan reads.
/// * `'ast` - The lifetime of the syntax tree the fn is in.
struct BodyScanner<'context, 'ast> {
    fn_item: &'context FnItem<'ast>,
    file_index: &'context FileIndex<'ast>,

    /// The closures, async or try blocks and generator macros around the current node, innermost
    /// last. `?` inside them doesn't leave the fn.
    nested_scopes: Vec<NestedScope>,

    /// The number of scopes around the current node whose literal errors don't set
    /// [`BodyFacts::has_literal_error`]: the nested scopes, and the in-place scopes that the scan
    /// runs at the fn's depth other than a closure called at an error site, such as
    /// `async { .. }.await` or `let x = (|| ..)();`.
    literal_error_nesting: usize,

    /// The closures bound with `let name = |..| ..;`, and the constructor fns bound with
    /// `let name = Type::ctor;`, as [`Self::constructor_path_binding`] finds them, by name.
    closure_bindings: HashMap<String, ClosureBinding>,

    /// The fn paths bound with `let name = path;`, by name, as [`Self::fn_path_binding`] finds
    /// them, other than the constructor fns of [`Self::closure_bindings`]. A call of such a name
    /// forwards nothing and is reported instead.
    fn_path_bindings: HashMap<String, FnPathBinding>,

    /// The errors bound with `let name = <error constructor>;`, by name.
    error_bindings: HashMap<String, ErrorSet>,

    /// The errors that unresolved helpers build, bound with `let name = <helper call>;`, by name,
    /// such as `error` in `let error = self.error_here(..);`.
    helper_error_bindings: HashMap<String, HelperErrorBinding>,

    /// The builders whose body the scan can't read, as [`Self::unread_builder`] finds them, of the
    /// errors bound with `let name = <builder call>;`, by name, such as `errors::too_large` for
    /// `error` in `let error = errors::too_large(9);`.
    unread_builder_bindings: HashMap<String, CalleePath>,

    /// The calls bound with `let name = <call>;`, by name.
    call_bindings: HashMap<String, CallBinding>,

    /// The tasks bound with `let name = spawn(..);`, by name. A traced task awaited or joined in a
    /// return position fails with a join error of a fixed head, and with what it runs. `?` turns
    /// the join errors of the others into some unknown variant of the fn's error type.
    spawned_bindings: HashMap<String, SpawnedTask>,

    /// The results of the traced tasks that run a closure or an async block of the body, which a
    /// `let` binds, by name, such as `r` in `let r = handle.await.expect(..);`. A use of such a
    /// name in a return position unwraps the scope, as the task's result does.
    scope_result_bindings: HashMap<String, ScopeResult>,

    /// The names bound with `let name = <operator expression>;`, such as `total` in
    /// `let total = reserved + usage;`, as [`is_operator_expr`] decides, whose value builds the
    /// fn's error where `Err(name)` returns it, as [`Self::record_err_call`] describes.
    operator_bindings: HashSet<String>,

    /// The names among [`Self::call_bindings`] bound with `let name = <sink call>;`, such as a
    /// `.collect()`, whose errors come from the items that the sink gathers, not from the sink.
    /// Other names don't take their binding over, as [`Self::forwarding_scrutinee`] and
    /// [`Self::record_call_binding`] describe.
    sink_bindings: HashSet<String>,

    /// The query builders bound with `let name = <builder>;`, by name, with their type's name.
    builder_bindings: HashMap<String, &'static str>,

    /// The names bound with `let` to an in-place scope whose value leaves the scope later, such as
    /// `async { .. }.await`, `(|| ..)()` or `inner(1)` of a `let` closure `inner`, to a call of a
    /// `let` binding of a fn path, or to a value that is always `Ok(..)`, as [`is_always_ok`]
    /// decides. Such a scope ran at the current depth, so its errors are already recorded, such a
    /// call is reported, and such a value carries no error, so the sites of the name record
    /// nothing.
    in_place_bindings: HashSet<String>,

    /// Where the value of each `let` binding of an in-place scope leaves its scope, by the `let`'s
    /// position, as [`Self::binding_exit_site`] finds it.
    in_place_let_sites: HashMap<Position, BindingExit>,

    /// The positions of the `let` bindings of in-place scopes that ran at their site, which bind
    /// their names in [`Self::in_place_bindings`].
    in_place_lets: HashSet<Position>,

    /// Where the values that names are bound to come from, by name, for messages, such as
    /// "`cursor`, bound from `store.open()`". A parameter's name in it also tells that a local
    /// binding shadows the parameter, so that the name no longer stands for the parameter.
    value_origins: HashMap<String, String>,

    /// What the method calls that closures are passed to tell about them, by the position of the
    /// closure's first `|`.
    closure_contexts: HashMap<Position, ClosureContext>,

    /// The positions of `Err(..)` calls and anyhow macros whose errors are already recorded: those
    /// that pass on a binding whose forwarding is recorded, and those that build the fn's own
    /// error, as [`Self::builds_own_error`] decides.
    forwarded_sites: HashSet<Position>,

    /// The calls whose error the `Err(binding)` pattern of the enclosing `match` arms and `if let`
    /// branches binds, by binding name, such as `foo()` for the `e` of an `Err(e) => ..` arm of
    /// `match foo()`.
    err_binding_calls: HashMap<String, ErrBinding>,

    /// The site where the value of the in-place closure or the awaited async block being visited
    /// leaves the fn, if any. `return`s in its body leave the fn there too.
    in_place_return_site: Option<Site>,

    /// How the `Err(binding)` that [`Self::forward_binding`] forwards maps the binding, which the
    /// calls of the scrutinee it classifies take unless they map their error themselves.
    binding_mapping: Mapping,

    /// The closures and async blocks of the fn's body, outside macro bodies, by the position of a
    /// closure's first `|` and of an async block's `async`.
    scope_index: HashMap<Position, ScopeRef<'ast>>,

    /// The error adaptor of the call whose passed scope, or of the traced task whose closure or
    /// async block, is being unwrapped, which maps the errors that leave the scope, as
    /// [`Self::map_exit`] describes.
    exit_adaptor: BoundAdaptor,

    /// The position of the obligation of the outermost call that a closure being unwrapped is
    /// passed to by name, or that calls such a closure by name, if any, where the obligations of
    /// the closure are recorded, so that a statement-level `allow` on the call covers them, as it
    /// does for a closure written in the call.
    exit_anchor: Option<Position>,

    /// The positions of the scopes being unwrapped, including the `let` closures called by name
    /// that [`Self::classify_let_closure_call`] unwraps, so that a closure that names itself
    /// through a shadowed `let` binding is unwrapped once.
    unwrapping: HashSet<Position>,

    /// The closure, and how its exits are mapped and converted, for each `let` closure that a call
    /// by name in a return position unwrapped. A later call with an equal key records nothing, so
    /// the closure's errors are recorded once, at the first such call. A later call that maps or
    /// converts its errors in another way, or whose plain value may be an opaque site where the
    /// earlier call's wasn't, runs the closure again, and the check keeps the first position of
    /// each obligation.
    unwrapped_let_closures: HashSet<LetClosureExit>,

    /// The positions of the calls of `let` closures by name that
    /// [`Self::classify_let_closure_call`] classifies at the fn's depth, where the opaque sites of
    /// nested scopes don't count, since the closure's sites are recorded at the fn's depth.
    let_closure_call_positions: HashSet<Position>,

    /// The site where the value of the closure passed to a call being unwrapped leaves the fn, if
    /// any. A value there that isn't error-shaped, such as a variable, is no opaque site: the
    /// closure may return a plain value.
    unwrapped_value_site: Option<Site>,

    /// Whether the closure passed to a call being unwrapped may declare its return type instead of
    /// documenting a call that is its value: it declares none, its body isn't an async block, and
    /// nothing in it returns a `Result`, as [`closure_has_result_evidence`] decides.
    unwrapped_closure_can_annotate: bool,

    /// The opaque sites, by position. A position visited at several depths, such as one in an
    /// in-place closure, keeps the record of the shallowest depth.
    opaque_sites: BTreeMap<Position, RecordedSite>,

    /// The renderings of the operands of the `?` operators visited, as written, by the position of
    /// the `?`.
    try_operand_texts: HashMap<Position, String>,

    /// The origins of the `let` bindings of in-place scopes, such as "`r`, bound from an awaited
    /// async block", by the position of the `?` where the binding's value leaves its scope.
    in_place_try_exit_origins: HashMap<Position, String>,

    /// For each block being visited, innermost last, the bindings that its `let` statements
    /// replaced, which are restored when the block ends.
    block_replaced_bindings: Vec<Vec<(String, NameBindings)>>,

    /// The calls of the names of [`Self::fn_path_bindings`], by the position of the name.
    fn_path_binding_calls: BTreeMap<Position, FnPathBindingCall>,

    /// The constructors whose data holds each path written in a value position of their arguments
    /// or fields, outermost first, by the position of the path, as
    /// [`Self::record_constructor_data`] finds them.
    data_constructors: HashMap<Position, Vec<SymbolPath>>,

    /// The data mentions, by the position of their path, which [`BodyFacts::data_mentions`] holds
    /// in source order.
    data_mentions: BTreeMap<Position, DataMention>,

    facts: BodyFacts,
}

impl<'ast> BodyScanner<'_, 'ast> {
    /// Records an obligation, mapped by [`Self::exit_adaptor`] as [`Self::map_exit`] describes, at
    /// `position`, or at [`Self::exit_anchor`] if it is set, with
    /// [`Obligation::is_unresolved_closure_value`] set to `is_unresolved_closure_value`. Inside a
    /// nested scope, only the obligation's callee is recorded, as a nested callee, or its builder,
    /// as a nested builder.
    fn record(
        &mut self,
        kind: ObligationKind,
        position: Position,
        is_unresolved_closure_value: bool,
    ) {
        if self.nested_scopes.is_empty() {
            let kind = self.map_exit(kind);
            let position = self.exit_anchor.unwrap_or(position);
            self.facts.obligations.push(Obligation {
                kind,
                position,
                is_unresolved_closure_value,
            });
        } else if let Some(callee) = kind.callee() {
            self.facts
                .nested_callees
                .extend(callee.paths().iter().cloned());
        } else if let ObligationKind::ReturnedFrom { builder, .. } = kind {
            self.facts.nested_builders.insert(builder);
        }
    }

    /// Maps `kind`, an obligation of a scope being unwrapped, by [`Self::exit_adaptor`], the
    /// adaptor that maps the errors leaving the scope:
    ///
    /// * No adaptor, an identity or a pass-through helper leaves `kind` as it is.
    /// * A conversion converts a callee's error that leaves unchanged.
    /// * Built errors map a callee's error into them, an `Either`.
    /// * A mapper with more than one target maps a callee's error in [`Mapping::Several`] ways.
    /// * An unknown mapper maps a callee's error into something unknown, an `EitherUnknown`.
    /// * A context wraps a callee's error in an anyhow context, and a `Direct` or a `ReturnedFrom`
    ///   error as [`Self::context_mapping`] tells.
    /// * A mapper maps a `Direct` or a `ReturnedFrom` error as [`Self::exit_mapping`] describes.
    ///
    /// A `HelperError` is left as it is.
    ///
    /// # Returns
    ///
    /// The mapped obligation.
    fn map_exit(&self, kind: ObligationKind) -> ObligationKind {
        let mapper = match &self.exit_adaptor {
            BoundAdaptor::None => return kind,
            BoundAdaptor::Context => {
                return kind.remapped(Mapping::Context, self.context_mapping());
            }
            BoundAdaptor::MapErr { mapper } => mapper,
        };
        match (mapper, kind) {
            (_, ObligationKind::Direct { error, mapping }) => {
                let mapping = self.exit_mapping(mapper, mapping, error.error_type.as_ref());
                ObligationKind::Direct { error, mapping }
            }
            (
                _,
                ObligationKind::ReturnedFrom {
                    builder,
                    error_type,
                    mapping,
                },
            ) => {
                let mapping = self.exit_mapping(mapper, mapping, error_type.as_ref());
                ObligationKind::ReturnedFrom {
                    builder,
                    error_type,
                    mapping,
                }
            }
            (
                Mapper::Conversion { target },
                ObligationKind::Forward {
                    callee,
                    mapping: Mapping::Unchanged,
                },
            ) => ObligationKind::Forward {
                callee,
                mapping: Mapping::Converted {
                    target: target.clone(),
                },
            },
            (
                Mapper::Errors { errors },
                ObligationKind::Forward { callee, .. }
                | ObligationKind::Either { callee, .. }
                | ObligationKind::EitherUnknown { callee, .. },
            ) => ObligationKind::Either {
                callee,
                errors: errors.clone(),
            },
            (Mapper::Several { built, has_unnamed }, kind) => {
                let mapping = Mapping::Several {
                    built: built.clone(),
                    has_unnamed: *has_unnamed,
                };
                kind.remapped(mapping.clone(), mapping)
            }
            (
                Mapper::Unknown { description },
                ObligationKind::Forward { callee, .. }
                | ObligationKind::Either { callee, .. }
                | ObligationKind::EitherUnknown { callee, .. },
            ) => ObligationKind::EitherUnknown {
                callee,
                mapper: description.clone(),
            },
            (_, kind) => kind,
        }
    }

    /// Maps a `Direct` or a `ReturnedFrom` error of `error_type`, if the scan knows it, that leaves
    /// a scope being unwrapped mapped as `mapping` tells, by `mapper`, the mapper of
    /// [`Self::exit_adaptor`]:
    ///
    /// * A conversion converts an error that leaves unchanged, unless it is of the conversion's
    ///   target type already.
    /// * Built errors map it into them.
    /// * A mapper with more than one target maps it in [`Mapping::Several`] ways.
    /// * An unknown mapper maps it into a type the scan can't name.
    /// * Any other mapper leaves `mapping` as it is.
    ///
    /// # Returns
    ///
    /// The mapping of the error once it leaves the scope.
    fn exit_mapping(
        &self,
        mapper: &Mapper,
        mapping: Mapping,
        error_type: Option<&SymbolPath>,
    ) -> Mapping {
        match (mapper, mapping) {
            (Mapper::Conversion { target }, Mapping::Unchanged) => {
                let is_of_target = target.as_ref().is_some_and(|target| {
                    error_type.is_some_and(|error_type| {
                        self.file_index
                            .names_same_type(&self.fn_item.scope, error_type, target)
                    })
                });
                if is_of_target {
                    Mapping::Unchanged
                } else {
                    Mapping::Converted {
                        target: target.clone(),
                    }
                }
            }
            (Mapper::Errors { errors }, _) => Mapping::Into {
                errors: errors.clone(),
            },
            (Mapper::Several { built, has_unnamed }, _) => Mapping::Several {
                built: built.clone(),
                has_unnamed: *has_unnamed,
            },
            (Mapper::Unknown { .. }, _) => Mapping::Converted { target: None },
            (_, mapping) => mapping,
        }
    }

    /// # Returns
    ///
    /// The mapping of a `Direct` error that `.context(..)` or `.with_context(..)` wraps: none in an
    /// `anyhow` fn, whose every error is an `anyhow::Error`, and a mapping into `anyhow::Error`
    /// otherwise.
    fn context_mapping(&self) -> Mapping {
        if self.fn_item.is_anyhow {
            Mapping::Unchanged
        } else {
            Mapping::Into {
                errors: vec![anyhow_error_spellings()],
            }
        }
    }

    /// Records the obligation of a call to `callee` whose error leaves the fn at `site`, mapped as
    /// `mapping` tells, or as [`Self::binding_mapping`] tells if `mapping` is
    /// [`Mapping::Unchanged`]:
    ///
    /// * A recursive call records nothing.
    /// * A possibly recursive call records only its callee, as a nested callee.
    /// * A call whose value leaves unchanged at a plain value site, as
    ///   [`Self::is_plain_value_site`] decides, records nothing if its callee is declared to return
    ///   something other than a `Result`, as [`Callee::declared_return`] tells.
    /// * Any other call is a `Forward` obligation, recorded with its passed scopes as
    ///   [`Self::record_call`] does. At the value site of a closure passed to a call being
    ///   unwrapped, a call whose return type the scan can't resolve sets
    ///   [`Obligation::is_unresolved_closure_value`] if the closure may declare its return type, as
    ///   [`Self::unwrapped_closure_can_annotate`] tells.
    fn record_forward(&mut self, callee: Callee, site: Site, mapping: Mapping) {
        match callee.recursion {
            Recursion::No => {}
            Recursion::Certain => return,
            Recursion::Possible => {
                self.facts
                    .nested_callees
                    .extend(callee.spellings.paths().iter().cloned());
                return;
            }
        }
        let position = site.position_or(callee.position);
        let mapping = match mapping {
            Mapping::Unchanged => self.binding_mapping.clone(),
            mapping => mapping,
        };
        let is_plain_value = mapping == Mapping::Unchanged && self.is_plain_value_site(site);
        if is_plain_value && callee.declared_return == DeclaredReturn::NotResult {
            return;
        }
        let is_unresolved_closure_value = is_plain_value
            && callee.declared_return == DeclaredReturn::Unknown
            && self.unwrapped_closure_can_annotate;
        let kind = ObligationKind::Forward {
            callee: callee.spellings,
            mapping,
        };
        self.record_call(
            kind,
            position,
            &callee.passed_scopes,
            site,
            is_unresolved_closure_value,
        );
    }

    /// Decides whether `site` is where a plain value leaves a closure or an async block: the value
    /// site of a closure passed to a call being unwrapped, as [`Self::unwrapped_value_site`]
    /// describes, or a tail site inside a nested scope. The fn's own tail and `?` sites, whose
    /// values are `Result`s, are none.
    ///
    /// # Returns
    ///
    /// Whether `site` is such a site.
    fn is_plain_value_site(&self, site: Site) -> bool {
        if self.nested_scopes.is_empty() {
            self.unwrapped_value_site == Some(site)
        } else {
            site == Site::Tail
        }
    }

    /// Records that `callee`'s error leaves the fn at `site` through a mapping the scan can't
    /// resolve, which `mapper` describes, as an `EitherUnknown` obligation recorded with its passed
    /// scopes as [`Self::record_call`] does.
    fn record_either_unknown(&mut self, callee: Callee, mapper: String, site: Site) {
        let position = site.position_or(callee.position);
        let kind = ObligationKind::EitherUnknown {
            callee: callee.spellings,
            mapper,
        };
        self.record_call(kind, position, &callee.passed_scopes, site, false);
    }

    /// Records `kind`, the obligation at `position` of a call whose error leaves the fn at `site`,
    /// with [`Obligation::is_unresolved_closure_value`] set to `is_unresolved_closure_value`, and
    /// unwraps the closures and async blocks of `passed_scopes` that the call is passed, as
    /// [`Self::unwrap_scope`] describes, with the adaptor that maps the call's error as `kind`
    /// tells. The obligations of a closure passed by name are recorded at `position`, as
    /// [`Self::exit_anchor`] describes.
    fn record_call(
        &mut self,
        kind: ObligationKind,
        position: Position,
        passed_scopes: &[PassedScope],
        site: Site,
        is_unresolved_closure_value: bool,
    ) {
        let adaptor = match &kind {
            ObligationKind::Forward { mapping, .. } => BoundAdaptor::from(mapping),
            ObligationKind::Either { errors, .. } => BoundAdaptor::MapErr {
                mapper: Mapper::Errors {
                    errors: errors.clone(),
                },
            },
            ObligationKind::EitherUnknown { mapper, .. } => BoundAdaptor::MapErr {
                mapper: Mapper::Unknown {
                    description: mapper.clone(),
                },
            },
            ObligationKind::Direct { .. }
            | ObligationKind::HelperError { .. }
            | ObligationKind::ReturnedFrom { .. } => BoundAdaptor::None,
        };
        self.record(kind, position, is_unresolved_closure_value);
        for passed_scope in passed_scopes {
            let outer_anchor = self.exit_anchor;
            if passed_scope.is_named {
                self.exit_anchor = outer_anchor.or(Some(position));
            }
            self.unwrap_scope(passed_scope.position, site, adaptor.clone(), true);
            self.exit_anchor = outer_anchor;
        }
    }

    /// Unwraps the closure or async block at `scope_position`, whose errors leave the fn at `site`
    /// mapped by `adaptor`: the closure passed to a call whose error leaves the fn, if
    /// `is_passed_to_call` is set, or what a traced spawned task runs. Its body is visited at the
    /// fn's depth, so its `?`, `return` and anyhow-macro sites leave the fn too, and its value and
    /// `return` values are classified at `site`, as for a closure that runs in place.
    ///
    /// * `adaptor` is composed with the adaptor of an enclosing unwrapped scope, as
    ///   [`BoundAdaptor::compose`] describes. The scope's own calls don't take the
    ///   [`Self::binding_mapping`] of the call it is passed to.
    /// * A closure passed to a call may return a plain value, so its value is no opaque site unless
    ///   it is error-shaped, as [`Self::unwrapped_value_site`] describes. A task's value is the
    ///   `Result` that an outer `?` unwraps.
    /// * A closure that returns an `Option`, or that declares a return type that isn't a `Result`,
    ///   as [`Self::closure_declares_no_result`] decides, isn't unwrapped.
    ///
    /// Nothing is unwrapped inside a nested scope, whose visit records the scope's callees as
    /// nested callees already, nor a scope outside [`Self::scope_index`], nor one being unwrapped.
    fn unwrap_scope(
        &mut self,
        scope_position: Position,
        site: Site,
        adaptor: BoundAdaptor,
        is_passed_to_call: bool,
    ) {
        if !self.nested_scopes.is_empty() {
            return;
        }
        let Some(scope) = self.scope_index.get(&scope_position).copied() else {
            return;
        };
        if let ScopeRef::Closure { closure } = scope
            && (closure_returns_option(closure) || self.closure_declares_no_result(closure))
        {
            return;
        }
        if !self.unwrapping.insert(scope_position) {
            return;
        }
        let can_annotate = is_passed_to_call
            && matches!(
                scope,
                ScopeRef::Closure { closure }
                    if matches!(closure.output, syn::ReturnType::Default)
                        && passed_async_block(&closure.body).is_none()
                        && !closure_has_result_evidence(closure)
            );
        let outer_can_annotate =
            std::mem::replace(&mut self.unwrapped_closure_can_annotate, can_annotate);
        let binding_mapping = std::mem::replace(&mut self.binding_mapping, Mapping::Unchanged);
        let outer_adaptor = self.exit_adaptor.clone();
        self.exit_adaptor = outer_adaptor.compose(adaptor);
        let value_site = is_passed_to_call.then_some(site);
        let outer_value_site = std::mem::replace(&mut self.unwrapped_value_site, value_site);
        let outer_return_site = self.in_place_return_site.replace(site);
        match scope {
            ScopeRef::Closure { closure } => {
                let bound_names = closure_bound_names(closure, None);
                self.with_bound_names(bound_names, |body_scanner| {
                    if let Some(expr_async) = passed_async_block(&closure.body) {
                        body_scanner.visit_block(&expr_async.block);
                        body_scanner.classify_block_value(&expr_async.block, site);
                    } else {
                        body_scanner.visit_expr(&closure.body);
                        body_scanner.classify_fallible(&closure.body, site);
                    }
                });
            }
            ScopeRef::Async { expr_async } => {
                self.visit_block(&expr_async.block);
                self.classify_block_value(&expr_async.block, site);
            }
        }
        self.in_place_return_site = outer_return_site;
        self.unwrapped_closure_can_annotate = outer_can_annotate;
        self.unwrapped_value_site = outer_value_site;
        self.exit_adaptor = outer_adaptor;
        self.binding_mapping = binding_mapping;
        self.unwrapping.remove(&scope_position);
    }

    /// Records an opaque site at `position`, where the error that `description` describes leaves
    /// its scope at `site`. Nothing is recorded in these cases:
    ///
    /// * `position` passes on a binding whose forwarding is already recorded.
    /// * The innermost nested scope returns an `Option`, so its `?` are no error sites.
    /// * `site` is a tail site inside a nested scope and `is_error_shaped` isn't set, since the
    ///   scope's value may be anything, such as the item of a `.map(..)`.
    /// * `site` is where the value of a closure passed to a call being unwrapped leaves, and
    ///   `is_error_shaped` isn't set, as [`Self::unwrapped_value_site`] describes.
    /// * `position` is in a nested scope and at a call of a `let` closure that the fn's depth
    ///   classifies, as [`Self::let_closure_call_positions`] describes.
    ///
    /// `is_error_shaped` tells whether the error is built in place, such as `Err(e)`, `.ok_or(e)`
    /// or an awaited task's join error. Otherwise it is a value that may be anything, such as a
    /// variable, which is an error at a `?` and at a tail site of the fn's own depth, whose type is
    /// a `Result`.
    ///
    /// A position recorded before keeps the record of the shallower depth.
    fn record_opaque(
        &mut self,
        position: Position,
        site: Site,
        is_error_shaped: bool,
        description: String,
    ) {
        if self.forwarded_sites.contains(&position) {
            return;
        }
        if let Some(nested_scope) = self.nested_scopes.last()
            && (nested_scope.returns_option || (!site.is_try() && !is_error_shaped))
        {
            return;
        }
        if !is_error_shaped
            && self.nested_scopes.is_empty()
            && self.unwrapped_value_site == Some(site)
        {
            return;
        }
        let depth = self.nested_scopes.len();
        if depth > 0 && self.let_closure_call_positions.contains(&position) {
            return;
        }
        let recorded_site = RecordedSite {
            opaque_site: OpaqueSite {
                position,
                description,
                nested_scope: self
                    .nested_scopes
                    .last()
                    .map(|nested_scope| nested_scope.kind),
            },
            depth,
        };
        match self.opaque_sites.get(&position) {
            Some(recorded) if recorded.depth <= depth => {}
            _ => {
                self.opaque_sites.insert(position, recorded_site);
            }
        }
    }

    /// Records an opaque site for the value `expr`, which leaves its scope at `site`, at the `?` of
    /// a [`Site::Try`] or at the start of `expr`, described as [`Self::describe`] does.
    /// `is_error_shaped` is as for [`Self::record_opaque`].
    fn record_opaque_value(&mut self, expr: &syn::Expr, site: Site, is_error_shaped: bool) {
        let position = site.position_or(span::start_position(expr.span()));
        let description = self.describe(expr, site, &self.site_origin(expr));
        self.record_opaque(position, site, is_error_shaped, description);
    }

    /// # Returns
    ///
    /// The description of `expr`, whose value leaves its scope at `site` and comes from `origin`:
    /// "`operand?` forwards \<origin\>" at a `?`, where `operand` is the `?`'s operand as written,
    /// or `expr` if it can't be rendered, and "`expr` returns \<origin\>" otherwise. At the `?` of
    /// the `let` binding of an in-place scope, the origin is the binding's, "whose value is
    /// \<origin\>".
    fn describe(&self, expr: &syn::Expr, site: Site, origin: &str) -> String {
        let origin = match site {
            Site::Try { question_position } => self
                .in_place_try_exit_origins
                .get(&question_position)
                .map_or_else(
                    || origin.to_owned(),
                    |binding_origin| format!("{binding_origin}, whose value is {origin}"),
                ),
            Site::Tail => origin.to_owned(),
        };
        let text = match site {
            Site::Try { question_position } => self
                .try_operand_texts
                .get(&question_position)
                .cloned()
                .or_else(|| expr_text::render_or_last_method(expr)),
            Site::Tail => expr_text::render_or_last_method(expr),
        };
        match (site, text) {
            (Site::Try { .. }, Some(text)) => format!("`{text}?` forwards {origin}"),
            (Site::Tail, Some(text)) => format!("`{text}` returns {origin}"),
            (Site::Try { .. }, None) => format!("a `?` forwards {origin}"),
            (Site::Tail, None) => format!("a returned value is {origin}"),
        }
    }

    /// Records the errors that leave the fn at `position`:
    ///
    /// * Each error of `error_set` is a `Direct` obligation. If `converts` is set, it is converted
    ///   into the fn's own error type first, as [`Self::convert`] describes. If `explicit` is an
    ///   explicit conversion, an error that no `From` conversion of the file respells and that
    ///   isn't of the conversion's target type already is mapped by it.
    /// * A literal branch is a literal error.
    ///
    /// # Returns
    ///
    /// Whether some branch of `error_set` is unknown or a value, which the caller records as an
    /// opaque site unless it can attribute it.
    fn record_error_set(
        &mut self,
        error_set: ErrorSet,
        position: Position,
        converts: bool,
        explicit: &Mapping,
    ) -> bool {
        if error_set.has_literal && self.literal_error_nesting == 0 {
            self.facts.has_literal_error = true;
        }
        for error in error_set.errors {
            let is_of_target = match explicit {
                Mapping::Converted {
                    target: Some(target),
                } => error.error_type.as_ref().is_some_and(|error_type| {
                    self.file_index
                        .names_same_type(&self.fn_item.scope, error_type, target)
                }),
                _ => false,
            };
            let (error, is_respelled) = self.convert_error(error, converts, false);
            let mapping = if is_respelled || is_of_target {
                Mapping::Unchanged
            } else {
                explicit.clone()
            };
            self.record(ObligationKind::Direct { error, mapping }, position, false);
        }
        error_set.has_unknown || error_set.has_value
    }

    /// Traces where the value of `expr` comes from, for a message that names the value inside
    /// another origin, such as "an item of \<origin\>", as [`Self::origin`] does. A name that the
    /// scan can't trace is the name itself.
    ///
    /// # Returns
    ///
    /// The origin.
    fn origin_of(&self, expr: &syn::Expr) -> String {
        self.origin(expr, false)
    }

    /// Traces where the value of `expr`, which is an error site's value, comes from, as
    /// [`Self::origin`] does. A name that the scan can't trace is [`UNTRACED_ORIGIN`].
    ///
    /// # Returns
    ///
    /// The origin.
    fn site_origin(&self, expr: &syn::Expr) -> String {
        self.origin(expr, true)
    }

    /// Traces where the value of `expr` comes from, for messages, after peeling `.await`,
    /// parentheses, conversions, the future wrappers that [`peel_future_wrappers`] peels, error
    /// adaptors and `.clone()`. A wrapper method, as [`is_future_wrapper_method_call`] matches it,
    /// is peeled only if a `.await` is peeled before it:
    ///
    /// * A name gives the origin that its binding records, or names it as a parameter. Otherwise,
    ///   it is [`UNTRACED_ORIGIN`] if `is_site_value` is set, since a message would only repeat the
    ///   name of the site, and the name itself if not.
    /// * A field is "the field `a.b`".
    /// * A call whose callee can't be named is "the result of an unnamed callee".
    /// * Anything else is "the value of" its rendering.
    ///
    /// # Returns
    ///
    /// The origin, or [`UNTRACED_ORIGIN`] if `expr` can't be rendered.
    fn origin(&self, expr: &syn::Expr, is_site_value: bool) -> String {
        let PeeledErrorAdaptors {
            mut expr,
            mut is_awaited,
        } = peel_awaited_error_adaptors(expr);
        loop {
            let peeled = match expr {
                syn::Expr::MethodCall(method_call)
                    if method_call.method == "clone" && method_call.args.is_empty() =>
                {
                    peel_awaited_error_adaptors(&method_call.receiver)
                }
                _ => match conversion_operand(expr) {
                    Some(converted) => peel_awaited_error_adaptors(converted),
                    None => break,
                },
            };
            expr = peeled.expr;
            is_awaited |= peeled.is_awaited;
        }
        if future_wrapper_operand(expr).is_some()
            && (is_awaited || !is_future_wrapper_method_call(expr))
        {
            return self.origin(&peel_future_wrappers(expr), is_site_value);
        }
        match expr {
            syn::Expr::Path(expr_path) if let Some(ident) = expr_path.path.get_ident() => {
                let name = ident.to_string();
                self.value_origins.get(&name).cloned().unwrap_or_else(|| {
                    if self.fn_item.param_names.contains(&name) {
                        format!("the parameter `{name}`")
                    } else if is_site_value {
                        UNTRACED_ORIGIN.to_owned()
                    } else {
                        format!("`{name}`")
                    }
                })
            }
            syn::Expr::Field(_) => expr_text::render(expr).map_or_else(
                || UNTRACED_ORIGIN.to_owned(),
                |text| format!("the field `{text}`"),
            ),
            syn::Expr::Call(call) if !matches!(peel_parens(&call.func), syn::Expr::Path(_)) => {
                "the result of an unnamed callee".to_owned()
            }
            _ => expr_text::render(expr).map_or_else(
                || UNTRACED_ORIGIN.to_owned(),
                |text| format!("the value of `{text}`"),
            ),
        }
    }

    /// Converts errors into the fn's own error type, as `?` and `.into()` do, if `converts` is set,
    /// as [`Self::convert_error`] describes.
    ///
    /// # Returns
    ///
    /// The converted errors.
    fn convert(&self, errors: Vec<Spellings>, converts: bool) -> Vec<Spellings> {
        errors
            .into_iter()
            .map(|error| self.convert_error(error, converts, false).0)
            .collect()
    }

    /// Converts the errors that a mapper builds into the fn's own error type, as [`Self::convert`]
    /// does, but keeps the spelling of the mapper as the primary one.
    ///
    /// # Returns
    ///
    /// The converted errors.
    fn convert_mapped(&self, errors: Vec<Spellings>, converts: bool) -> Vec<Spellings> {
        errors
            .into_iter()
            .map(|error| self.convert_error(error, converts, true).0)
            .collect()
    }

    /// Converts `error` into the fn's own error type, as `?` and `.into()` do, if `converts` is set
    /// and the fn isn't an `anyhow` fn.
    ///
    /// An error whose type has a `From` conversion into the own error type in the file, through an
    /// `impl From` item or a `#[from]` field, is respelled: the variants that the conversion builds
    /// come first, and the spellings from before after them, or the other way round if
    /// `keeps_primary` is set. Other errors are left as they are.
    ///
    /// # Returns
    ///
    /// A tuple containing:
    ///
    /// * The converted error.
    /// * Whether a `From` conversion of the file respelled it.
    fn convert_error(
        &self,
        error: Spellings,
        converts: bool,
        keeps_primary: bool,
    ) -> (Spellings, bool) {
        let Some(own_error_type) = self
            .fn_item
            .own_error_type
            .as_ref()
            .filter(|_| converts && !self.fn_item.is_anyhow)
        else {
            return (error, false);
        };
        let Some(variants) = error
            .error_type
            .as_ref()
            .and_then(|error_type| self.file_index.convert(error_type, own_error_type.last()))
        else {
            return (error, false);
        };
        let converted_from = Some(error.primary().clone());
        let (mut paths, later) = if keeps_primary {
            (error.paths, variants)
        } else {
            (variants, error.paths)
        };
        for path in later {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        let respelled = Spellings {
            paths,
            error_type: Some(own_error_type.clone()),
            converted_from,
        };
        (respelled, true)
    }

    /// Finds the type that `expr` converts into, if it is an explicit conversion:
    ///
    /// * `x.into()`, `Into::into(x)`, `From::from(x)` and `Box::new(x)` convert into the fn's own
    ///   error type.
    /// * `X::from(x)` converts into `X`.
    ///
    /// # Returns
    ///
    /// The conversion as a [`Mapping::Converted`], or [`None`] if `expr` isn't a conversion.
    fn explicit_conversion(&self, expr: &syn::Expr) -> Option<Mapping> {
        let own_error_type = || Mapping::Converted {
            target: self.fn_item.own_error_type.clone(),
        };
        match peel_parens(expr) {
            syn::Expr::MethodCall(method_call)
                if method_call.method == "into" && method_call.args.is_empty() =>
            {
                Some(own_error_type())
            }
            syn::Expr::Call(call) if is_conversion_fn(&call.func) => {
                let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
                    return None;
                };
                self.conversion_fn_target(&self.symbol(&expr_path.path)?)
            }
            _ => None,
        }
    }

    /// # Returns
    ///
    /// The conversion that the conversion fn `path` makes, as [`Self::explicit_conversion`]
    /// describes, or [`None`] if `path` is no conversion fn.
    fn conversion_fn_target(&self, path: &SymbolPath) -> Option<Mapping> {
        match (path.qualifier(), path.last()) {
            (Some("Into"), "into") | (Some("From"), "from") | (Some("Box"), "new") => {
                Some(Mapping::Converted {
                    target: self.fn_item.own_error_type.clone(),
                })
            }
            (Some(_), "from") => Some(Mapping::Converted {
                target: path.parent(),
            }),
            _ => None,
        }
    }

    /// Finds how `passed`, the argument of an `Err(..)` that passes on a binding, maps the binding:
    /// an explicit conversion, as [`Self::explicit_conversion`] finds it, maps it into the type it
    /// converts into, and `.context(..)`, `.with_context(..)` and `anyhow!(..)` wrap it in an
    /// anyhow context, looking through `.clone()`.
    ///
    /// # Returns
    ///
    /// The mapping.
    fn passed_binding_mapping(&self, passed: &syn::Expr) -> Mapping {
        let mut expr = passed;
        loop {
            let peeled = peel_await_and_parens(expr);
            if let Some(mapping) = self.explicit_conversion(peeled) {
                return mapping;
            }
            match peeled {
                syn::Expr::MethodCall(method_call)
                    if method_call.method == "clone" && method_call.args.is_empty() =>
                {
                    expr = &method_call.receiver;
                }
                syn::Expr::MethodCall(method_call) if is_context_call(method_call) => {
                    return Mapping::Context;
                }
                syn::Expr::Macro(expr_macro)
                    if macros::kind(&expr_macro.mac) == MacroKind::Anyhow =>
                {
                    return Mapping::Context;
                }
                _ => return Mapping::Unchanged,
            }
        }
    }

    /// # Returns
    ///
    /// `path` as a symbol path normalized in the fn's scope, or [`None`] if nothing is left of it.
    fn symbol(&self, path: &syn::Path) -> Option<SymbolPath> {
        SymbolPath::from_syn_path(path).map(|symbol_path| self.fn_item.scope.normalize(symbol_path))
    }

    /// Spells the callee of a call to `path`, normalized as [`Self::symbol`] normalizes it:
    ///
    /// * A one-segment path that a parameter or a local binding in effect binds, as
    ///   [`Self::is_local_binding`] decides, is a `Local`.
    /// * A path whose first segment is a type parameter in scope is a `Generic`.
    /// * Any other path is a `Path`.
    ///
    /// # Returns
    ///
    /// The spelling, or [`None`] if nothing is left of `path`.
    fn callee_path(&self, path: &syn::Path) -> Option<CalleePath> {
        let symbol_path = self.symbol(path)?;
        let first = path.segments.first()?.ident.to_string();
        let form = if path.segments.len() == 1 && self.is_local_binding(&first) {
            CallForm::Local
        } else if self.fn_item.scope.is_generic_param(&first) {
            CallForm::Generic
        } else {
            CallForm::Path
        };
        Some(CalleePath {
            path: symbol_path,
            form,
            is_rooted: is_rooted_syn_path(path),
        })
    }

    /// Classifies an expression whose value leaves the fn at `site`, as
    /// [`Self::classify_fallible_value`] describes, where `expr` isn't known to be a future that
    /// the fn runs.
    fn classify_fallible(&mut self, expr: &syn::Expr, site: Site) {
        self.classify_fallible_value(expr, site, false);
    }

    /// Classifies `future`, a future that the fn runs, such as one of `try_join!(..)`, whose value
    /// leaves the fn at `site`, as [`Self::classify_fallible_value`] describes.
    fn classify_future(&mut self, future: &syn::Expr, site: Site) {
        self.classify_fallible_value(future, site, true);
    }

    /// Classifies an expression whose value leaves the fn at `site`, which is a future that the fn
    /// runs if `is_future` is set or `expr` is awaited. Every source that can't be named is an
    /// opaque site, which [`Self::record_opaque`] records:
    ///
    /// * An async block awaited directly, such as `async { .. }.await`, or run by `block_on(..)`,
    ///   such as `rt.block_on(async { .. })`, also behind a future wrapper, runs in place, as
    ///   [`Self::classify_in_place_async`] describes.
    /// * A variable bound to an in-place scope, such as `let x = async { .. }.await;`, also to a
    ///   plain block, or to a value that is always `Ok(..)`, as [`is_always_ok`] decides, under the
    ///   adaptors that [`peel_forwarding_adaptors`] peels, records nothing, since the scope's
    ///   errors are recorded where it runs.
    /// * A call of a `let` binding of a fn path, under error adaptors, records nothing, since the
    ///   call is reported instead, as [`Self::fn_path_bindings`] describes.
    /// * A traced spawned task awaited or joined, also under a timeout, as [`Self::traced_join`]
    ///   finds it, under error adaptors, fails with a join error of a fixed head, a `Direct` error
    ///   mapped by the outermost adaptor, as [`Self::record_join_failure`] records it. The task's
    ///   own result, the value of `handle.await?` or of `handle.join().expect(..)`, or a variable
    ///   bound to it, as [`Self::joined_task`] finds it, is what the task runs, as
    ///   [`Self::classify_task`] classifies it.
    /// * Any other awaited `spawn(..)` or `spawn_blocking(..)` fails with a join error, which is an
    ///   opaque site.
    /// * A future wrapper, such as `Box::pin(x)`, around anything but a closure or an async block
    ///   of the body, as [`wrapped_future`] finds it, is classified as the future `x` it wraps, as
    ///   [`Self::classify_wrapped_future`] describes. A wrapper method, such as `x.boxed()`, is one
    ///   only in a future, so `self.builder().boxed()?` forwards `boxed`.
    /// * A conversion such as `x.into()` is classified through `x`. A converted value that isn't a
    ///   call is an opaque site.
    /// * `Err(..)` returns its argument's errors directly, and `Ok(..)` and `Some(..)` return none.
    /// * A call that runs a closure in place, as [`in_place_closure`] finds it, is classified by
    ///   [`Self::classify_in_place_closure`], and so is a call of a `let` closure by name, as
    ///   [`Self::classify_let_closure_call`] describes.
    /// * The sink fns, such as `try_join_all(..)`, are classified through the items of their
    ///   argument, as [`Self::classify_produced_items`] describes.
    /// * Other calls forward their callee, which [`Self::record_forward`] records. A call of a
    ///   closure bound with `let` that isn't unwrapped, as [`Self::classify_let_closure_call`]
    ///   describes, forwards the callee of the closure's value, or returns the errors of a value
    ///   such as `|| Err(Error::A)` directly. A call whose callee can't be named, such as a field,
    ///   is an opaque site.
    /// * Method calls are classified by [`Self::classify_method_call`].
    /// * `?` expressions are classified by [`Self::classify_inner_try`].
    /// * Blocks and `if` are classified through their tail expressions, and `match` as
    ///   [`Self::classify_match_value`] describes.
    /// * Macros are classified by [`Self::classify_macro_value`].
    /// * A variable bound with `let x = <call>;` forwards the call's callee, as
    ///   [`CallBinding::resolve`] resolves it for a future or for any other value.
    /// * A variable bound with `let x = spawn(..);` that isn't traced is an opaque site, since `?`
    ///   converts its join error.
    /// * A callable parameter, such as an awaited `fut: impl Future<Output = Result<..>>`, forwards
    ///   the parameter.
    /// * Any other variable or field, an index and a dereference are opaque sites.
    /// * Anything else is an opaque site at a `?` site, and nothing at a tail site.
    fn classify_fallible_value(&mut self, expr: &syn::Expr, site: Site, is_future: bool) {
        let is_awaited = matches!(peel_parens(expr), syn::Expr::Await(_));
        if let syn::Expr::Path(expr_path) = peel_forwarding_adaptors(expr)
            && let Some(ident) = expr_path.path.get_ident()
            && self.in_place_bindings.contains(&ident.to_string())
        {
            return;
        }
        if self.is_fn_path_binding_call(expr) {
            return;
        }
        if let Some(expr_async) = awaited_async_block(expr).or_else(|| blocked_on_async_block(expr))
        {
            self.classify_in_place_async(&expr_async, site);
            return;
        }
        if let Some((failure, _)) = self.traced_join(peel_join_adaptors(expr)) {
            let adaptor = self.bound_adaptor(expr, false);
            self.record_join_failure(failure, expr, site, &adaptor);
            return;
        }
        if let Some((task, adaptor)) = self.joined_task(expr) {
            self.classify_task(task, expr, site, adaptor);
            return;
        }
        if is_awaited_spawn(expr) {
            self.record_join_error(expr, site, "the join error of a spawned task");
            return;
        }
        let operand = peel_await_and_parens(expr);
        if let Some(wrapped) = wrapped_future(operand, is_future || is_awaited) {
            self.classify_wrapped_future(expr, &wrapped, site);
            return;
        }
        if let Some(converted) = conversion_operand(operand) {
            if matches!(
                peel_await_and_parens(converted),
                syn::Expr::Call(_) | syn::Expr::MethodCall(_)
            ) {
                self.classify_fallible(converted, site);
            } else {
                self.record_opaque_value(expr, site, false);
            }
            return;
        }
        match operand {
            syn::Expr::Call(call) => self.classify_call(expr, call, site, is_future || is_awaited),
            syn::Expr::MethodCall(method_call) => {
                self.classify_method_call(method_call, operand, site, is_awaited);
            }
            syn::Expr::Try(inner_try) => self.classify_inner_try(expr, inner_try, site),
            syn::Expr::Block(expr_block) => self.classify_block_value(&expr_block.block, site),
            syn::Expr::Unsafe(expr_unsafe) => self.classify_block_value(&expr_unsafe.block, site),
            syn::Expr::If(expr_if) => {
                let bound_names = self.let_condition_bound_names(&expr_if.cond);
                let err_bindings = self.if_let_err_bindings(expr_if);
                self.with_bound_names(bound_names, |body_scanner| {
                    body_scanner.with_err_bindings(err_bindings, true, |body_scanner| {
                        body_scanner.classify_block_value(&expr_if.then_branch, site);
                    });
                });
                if let Some((_, else_branch)) = &expr_if.else_branch {
                    self.classify_fallible(else_branch, site);
                }
            }
            syn::Expr::Match(expr_match) => self.classify_match_value(expr_match, site),
            syn::Expr::Macro(expr_macro) => self.classify_macro_value(&expr_macro.mac, site),
            syn::Expr::Return(_) => {}
            syn::Expr::Path(expr_path)
                if let Some(ident) = expr_path.path.get_ident()
                    && self.spawned_bindings.contains_key(&ident.to_string()) =>
            {
                let origin = format!("the join error of {}", self.origin_of(operand));
                self.record_join_error(expr, site, &origin);
            }
            syn::Expr::Path(expr_path)
                if let Some(ident) = expr_path.path.get_ident()
                    && let Some(call_binding) = self.call_bindings.get(&ident.to_string()) =>
            {
                let is_future = is_future || is_awaited;
                self.record_bound_forward(call_binding.clone().resolve(is_future), site);
            }
            syn::Expr::Path(expr_path)
                if let Some(callee) = self.callable_param_callee(&expr_path.path) =>
            {
                self.record_forward(callee, site, Mapping::Unchanged);
            }
            syn::Expr::Path(_)
            | syn::Expr::Field(_)
            | syn::Expr::Index(_)
            | syn::Expr::Unary(syn::ExprUnary {
                op: syn::UnOp::Deref(_),
                ..
            }) => {
                self.record_opaque_value(expr, site, false);
            }
            _ if site.is_try() => {
                self.record_opaque_value(expr, site, false);
            }
            _ => {}
        }
    }

    /// Classifies `wrapped`, the future that the future wrappers of `expr` wrap, as
    /// [`wrapped_future`] finds it, whose value leaves the fn at `site`, as that future. An awaited
    /// wrapper keeps an `x.collect()` awaited, as in `Box::pin(s.collect()).await`.
    fn classify_wrapped_future(&mut self, expr: &syn::Expr, wrapped: &syn::Expr, site: Site) {
        match peel_parens(wrapped) {
            syn::Expr::MethodCall(method_call)
                if method_call.method == "collect"
                    && matches!(peel_parens(expr), syn::Expr::Await(_)) =>
            {
                self.classify_method_call(method_call, peel_parens(wrapped), site, true);
            }
            _ => self.classify_future(wrapped, site),
        }
    }

    /// Classifies the arm bodies of `expr_match`, whose value leaves the fn at `site`, with the
    /// names that each arm's pattern binds, as [`Self::arm_bound_names`] finds them.
    fn classify_match_value(&mut self, expr_match: &syn::ExprMatch, site: Site) {
        for (arm_index, arm) in expr_match.arms.iter().enumerate() {
            let bound_names = self.arm_bound_names(expr_match, arm_index);
            let err_bindings = self
                .err_binding_call(&arm.pat, &expr_match.expr)
                .into_iter()
                .collect();
            self.with_bound_names(bound_names, |body_scanner| {
                body_scanner.with_err_bindings(err_bindings, true, |body_scanner| {
                    body_scanner.classify_fallible(&arm.body, site);
                });
            });
        }
    }

    /// Records the join error of the awaited task `expr`, which leaves its scope at `site` and
    /// comes from `origin`, as an opaque site.
    fn record_join_error(&mut self, expr: &syn::Expr, site: Site, origin: &str) {
        let position = site.position_or(span::start_position(expr.span()));
        self.record_opaque(position, site, true, self.describe(expr, site, origin));
    }

    /// Finds the task that `expr` awaits or joins, if the scan traces it to its spawn call: `expr`
    /// is `X.await` or `X.join()`, or the timeout's result under `?`, `.expect(..)` or `.unwrap()`
    /// of a timeout that runs `X`, as [`timed_out_future`] finds it, such as the
    /// `timeout(d, X).await?` of `timeout(d, X).await??`, where `X`, also as the value of a closure
    /// that runs in place, is a spawn call that [`spawn_task_arg`] traces, or a variable bound to
    /// one, also behind `&` or `&mut`, as in `(&mut handle).await`. An awaited or timed-out `X` may
    /// also be behind future wrappers, as [`peel_future_wrappers`] peels them, as in
    /// `Box::pin(tokio::spawn(run())).await`.
    ///
    /// # Returns
    ///
    /// [`None`] if `expr` doesn't await or join a traced task, or else a tuple containing:
    ///
    /// * How the task fails, by the form of `expr`.
    /// * What the task runs.
    fn traced_join(&self, expr: &syn::Expr) -> Option<(JoinFailure, TaskSource)> {
        let (failure, joined) = match peel_parens(expr) {
            syn::Expr::Await(expr_await) => (
                JoinFailure::TaskJoin,
                peel_future_wrappers(&expr_await.base),
            ),
            syn::Expr::MethodCall(method_call)
                if method_call.method == "join" && method_call.args.is_empty() =>
            {
                (
                    JoinFailure::ThreadPanic,
                    Cow::Borrowed(&*method_call.receiver),
                )
            }
            syn::Expr::Try(expr_try) => (
                JoinFailure::TaskJoin,
                peel_owned_future_wrappers(timed_out_future(&expr_try.expr)?),
            ),
            syn::Expr::MethodCall(method_call)
                if matches!(method_call.method.to_string().as_str(), "expect" | "unwrap") =>
            {
                (
                    JoinFailure::TaskJoin,
                    peel_owned_future_wrappers(timed_out_future(&method_call.receiver)?),
                )
            }
            _ => return None,
        };
        let mut handle: &syn::Expr = &joined;
        while let syn::Expr::Call(call) = peel_parens(handle)
            && let Some(closure) = in_place_closure(call)
        {
            handle = peel_block_tail(&closure.body);
        }
        if let Some(arg) = spawn_task_arg(handle) {
            return Some((failure, self.task_source(arg)));
        }
        let syn::Expr::Path(expr_path) = peel_references(handle) else {
            return None;
        };
        let spawned_task = self
            .spawned_bindings
            .get(&expr_path.path.get_ident()?.to_string())?;
        Some((failure, spawned_task.task_source.clone()?))
    }

    /// Finds the result of a traced task in `expr`, after peeling error adaptors: the value of a
    /// traced join, as [`Self::traced_join`] finds it, under `?`, `.expect(..)` or `.unwrap()`,
    /// such as `handle.await?` in `handle.await??`, or a variable bound to the result of a task
    /// that runs a closure or an async block, as [`Self::scope_result_bindings`] keeps it.
    ///
    /// # Returns
    ///
    /// [`None`] if `expr` isn't such a result, or else a tuple containing:
    ///
    /// * What the task runs.
    /// * The outermost error adaptor of `expr`, which maps the task's error, composed over the
    ///   adaptor of a bound result.
    fn joined_task(&self, expr: &syn::Expr) -> Option<(TaskSource, BoundAdaptor)> {
        if let syn::Expr::Path(expr_path) = peel_join_adaptors(expr)
            && let Some(ident) = expr_path.path.get_ident()
            && let Some(scope_result) = self.scope_result_bindings.get(&ident.to_string())
        {
            let task = TaskSource::Scope {
                position: scope_result.position,
            };
            let adaptor = self
                .bound_adaptor(expr, false)
                .compose(scope_result.adaptor.clone());
            return Some((task, adaptor));
        }
        let joined = match peel_join_adaptors(expr) {
            syn::Expr::Try(expr_try) => &*expr_try.expr,
            syn::Expr::MethodCall(method_call)
                if matches!(method_call.method.to_string().as_str(), "expect" | "unwrap") =>
            {
                &*method_call.receiver
            }
            _ => return None,
        };
        let (_, task) = self.traced_join(peel_join_adaptors(joined))?;
        Some((task, self.bound_adaptor(expr, false)))
    }

    /// Finds what the task that a spawn call passes `arg` to runs, after peeling the future
    /// wrappers that [`future_wrapper_operand`] matches:
    ///
    /// * A closure or an async block of the body, as [`Self::scope_index`] holds them, also one
    ///   that a `let` closure binding names.
    /// * A call, a variable bound to a call, or a fn path that [`Self::callable_path`] names, such
    ///   as the `compute` of `spawn_blocking(compute)`, a same-file free fn. A call or a variable
    ///   is bound as a future that the task runs, as [`Self::call_binding_in`] and
    ///   [`CallBinding::resolve`] bind it, so `spawn(c())` of `let c = || load().boxed();` runs
    ///   `load`.
    ///
    /// # Returns
    ///
    /// The task's source, which is [`TaskSource::Unknown`] for anything else, such as a field, a
    /// parameter that isn't callable, or a closure or an async block in a macro's arguments.
    fn task_source(&self, arg: &syn::Expr) -> TaskSource {
        let unwrapped = peel_future_wrappers(arg);
        let arg: &syn::Expr = &unwrapped;
        if let Some(position) = passed_scope_position(arg) {
            if self.scope_index.contains_key(&position) {
                return TaskSource::Scope { position };
            }
            return TaskSource::Unknown;
        }
        if is_call(arg) {
            return self
                .call_binding_in(arg, true)
                .map_or(TaskSource::Unknown, |call_binding| TaskSource::Call {
                    call_binding,
                });
        }
        let syn::Expr::Path(expr_path) = arg else {
            return TaskSource::Unknown;
        };
        if let Some(ident) = expr_path.path.get_ident() {
            let name = ident.to_string();
            if let Some(closure_binding) = self.closure_bindings.get(&name) {
                return match closure_binding.kind {
                    ClosureBindingKind::Closure { position, .. } => TaskSource::Scope { position },
                    ClosureBindingKind::ConstructorPath => closure_binding
                        .tail_callee
                        .clone()
                        .map_or(TaskSource::Unknown, |callee| TaskSource::Call {
                            call_binding: CallBinding::unadapted(callee),
                        }),
                };
            }
            if let Some(call_binding) = self.call_bindings.get(&name) {
                return TaskSource::Call {
                    call_binding: call_binding.clone().resolve(true),
                };
            }
            if self.value_origins.contains_key(&name) {
                return TaskSource::Unknown;
            }
        }
        self.callable_path(arg)
            .or_else(|| self.callable_param_callee(&expr_path.path))
            .map_or(TaskSource::Unknown, |callee| TaskSource::Call {
                call_binding: CallBinding::unadapted(callee),
            })
    }

    /// Records the join failure `failure` of a traced task, awaited or joined in `expr`, which
    /// leaves the fn at `site`: a `Direct` error of the failure's head, at the `?` of a
    /// [`Site::Try`] or at the start of `expr`, mapped by `adaptor`, the outermost error adaptor of
    /// `expr`. A `From` conversion of the file doesn't respell the head.
    fn record_join_failure(
        &mut self,
        failure: JoinFailure,
        expr: &syn::Expr,
        site: Site,
        adaptor: &BoundAdaptor,
    ) {
        let head = failure.head();
        let mapping = match adaptor {
            BoundAdaptor::None
            | BoundAdaptor::MapErr {
                mapper: Mapper::Identity | Mapper::PassThrough { .. },
            } => Mapping::Unchanged,
            BoundAdaptor::MapErr {
                mapper: Mapper::Conversion { target },
            } => Mapping::Converted {
                target: target.clone(),
            },
            BoundAdaptor::MapErr {
                mapper: Mapper::Errors { errors },
            } => Mapping::Into {
                errors: self.convert_mapped(errors.clone(), site.is_try()),
            },
            BoundAdaptor::MapErr {
                mapper: Mapper::Several { built, has_unnamed },
            } => Mapping::Several {
                built: self.convert_mapped(built.clone(), site.is_try()),
                has_unnamed: *has_unnamed,
            },
            BoundAdaptor::MapErr {
                mapper: Mapper::Unknown { .. },
            } => Mapping::Converted { target: None },
            BoundAdaptor::Context => self.context_mapping(),
        };
        let error = Spellings::of_error(head.clone(), Some(head));
        let position = site.position_or(span::start_position(expr.span()));
        self.record(ObligationKind::Direct { error, mapping }, position, false);
    }

    /// Classifies the error of a traced task, the result `expr` that leaves the fn at `site`, by
    /// what the task runs, mapped by `adaptor`:
    ///
    /// * A closure or an async block is unwrapped, as [`Self::unwrap_scope`] describes.
    /// * A call forwards its callee, mapped as the call's own adaptor tells.
    /// * Anything else is an opaque site.
    fn classify_task(
        &mut self,
        task: TaskSource,
        expr: &syn::Expr,
        site: Site,
        adaptor: BoundAdaptor,
    ) {
        match task {
            TaskSource::Scope { position } => self.unwrap_scope(position, site, adaptor, false),
            TaskSource::Call { call_binding } => {
                let outer_adaptor = self.exit_adaptor.clone();
                self.exit_adaptor = outer_adaptor.compose(adaptor);
                self.record_bound_forward(call_binding, site);
                self.exit_adaptor = outer_adaptor;
            }
            TaskSource::Unknown => {
                let position = site.position_or(span::start_position(expr.span()));
                self.record_opaque(
                    position,
                    site,
                    false,
                    self.describe(expr, site, "the error that the task itself returns"),
                );
            }
        }
    }

    /// Classifies the call `call` of `expr`, whose value leaves the fn at `site` and is a future
    /// that the fn runs if `is_future` is set, as [`Self::classify_fallible_value`] describes.
    fn classify_call(
        &mut self,
        expr: &syn::Expr,
        call: &syn::ExprCall,
        site: Site,
        is_future: bool,
    ) {
        if is_err_call(call) {
            self.record_err_call(call, site);
        } else if is_ok_or_some_call(call) {
        } else if let Some(closure) = in_place_closure(call) {
            self.classify_in_place_closure(closure, site, is_future);
        } else if let Some(closure) = self.called_let_closure(call)
            && self.classify_let_closure_call(call, closure, site, is_future)
        {
        } else if call_path_last(call)
            .is_some_and(|last| known_apis::SINK_FNS.contains(&last.as_str()))
        {
            let is_classified = call
                .args
                .first()
                .is_some_and(|items| self.classify_produced_items(items, site, true));
            if !is_classified {
                self.record_opaque_value(expr, site, false);
            }
        } else if let Some(callee) = self.callee_in(peel_await_and_parens(expr), is_future) {
            self.record_forward(callee, site, Mapping::Unchanged);
        } else if let Some(errors) = self.closure_value_errors(call) {
            let position = site.position_or(span::start_position(call.span()));
            for error in self.convert(errors, site.is_try()) {
                self.record(
                    ObligationKind::Direct {
                        error,
                        mapping: Mapping::Unchanged,
                    },
                    position,
                    false,
                );
            }
        } else {
            self.record_opaque_value(expr, site, false);
        }
    }

    /// # Returns
    ///
    /// The errors that `call` returns directly if it calls a closure bound with `let` and isn't
    /// unwrapped, as [`Self::classify_let_closure_call`] describes, as
    /// [`ClosureBindingKind::Closure`] holds them, or [`None`] otherwise.
    fn closure_value_errors(&self, call: &syn::ExprCall) -> Option<Vec<Spellings>> {
        let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
            return None;
        };
        let ident = expr_path.path.get_ident()?;
        let ClosureBindingKind::Closure { value_errors, .. } =
            &self.closure_bindings.get(&ident.to_string())?.kind
        else {
            return None;
        };
        value_errors.clone()
    }

    /// # Returns
    ///
    /// The callee of the initializer of `local_init` if it calls a constructor fn of an upper camel
    /// case type, such as `T::new(..)`, rather than a variant, or [`None`] otherwise.
    fn constructor_call_callee(&self, local_init: &syn::LocalInit) -> Option<Callee> {
        let init = peel_parens(&local_init.expr);
        let syn::Expr::Call(call) = peel_await_and_parens(init) else {
            return None;
        };
        let is_constructor_fn =
            call_path_last(call).is_some_and(|last| !is_upper_camel_case(&last));
        if !is_constructor_fn || local_init.diverge.is_some() {
            return None;
        }
        self.callee_of(init)
    }

    /// # Returns
    ///
    /// The callee of a callable parameter of the fn that `path` names, such as the future `fut` of
    /// `fut.await?`, or [`None`] if `path` names something else or a local binding shadows the
    /// parameter.
    fn callable_param_callee(&self, path: &syn::Path) -> Option<Callee> {
        let ident = path.get_ident()?;
        let name = ident.to_string();
        let is_callable_param = self.fn_item.callable_params.contains(&name);
        if !is_callable_param || self.value_origins.contains_key(&name) {
            return None;
        }
        Some(Callee {
            spellings: CalleeSpellings::new(CalleePath {
                path: SymbolPath::single(&name),
                form: CallForm::Local,
                is_rooted: false,
            }),
            position: span::start_position(ident.span()),
            recursion: Recursion::No,
            passed_scopes: Vec::new(),
            declared_return: DeclaredReturn::Unknown,
        })
    }

    /// Classifies the value of `block`, which leaves the fn at `site`: its tail expression, or a
    /// brace-delimited macro without `;` at its end, such as a `select! { .. }`. The block's own
    /// `let` bindings are in effect, as [`Self::bind_block_lets`] describes.
    fn classify_block_value(&mut self, block: &syn::Block, site: Site) {
        let replaced = self.bind_block_lets(block);
        match block.stmts.last() {
            Some(syn::Stmt::Expr(expr, None)) => self.classify_fallible(expr, site),
            Some(syn::Stmt::Macro(stmt_macro)) if stmt_macro.semi_token.is_none() => {
                self.classify_macro_value(&stmt_macro.mac, site);
            }
            _ => {}
        }
        self.restore_replaced_bindings(replaced);
    }

    /// Runs `classify` with the `let` bindings of the blocks around the value of `expr` in effect,
    /// as [`Self::bind_block_lets`] describes: the blocks that [`peel_block_tail`] peels, and an
    /// async block whose tail is the value.
    fn with_value_bindings(&mut self, expr: &syn::Expr, classify: impl FnOnce(&mut Self)) {
        let replaced = self.bind_value_lets(expr);
        classify(self);
        self.restore_replaced_bindings(replaced);
    }

    /// Binds the names of the `let` statements of the blocks around the value of `expr` again, as
    /// [`Self::with_value_bindings`] describes.
    ///
    /// # Returns
    ///
    /// The bindings that were replaced, the earliest of each name, for
    /// [`Self::restore_replaced_bindings`].
    fn bind_value_lets(&mut self, mut expr: &syn::Expr) -> Vec<(String, NameBindings)> {
        let mut replaced: Vec<(String, NameBindings)> = Vec::new();
        loop {
            let block = match peel_parens(expr) {
                syn::Expr::Block(expr_block) => &expr_block.block,
                syn::Expr::Async(expr_async) => &expr_async.block,
                _ => return replaced,
            };
            let block_replaced = self.bind_block_lets(block);
            add_earliest_bindings(&mut replaced, block_replaced);
            match blocks::tail(block) {
                Some(tail) => expr = tail,
                None => return replaced,
            }
        }
    }

    /// Binds the names of the top-level `let` statements of `block` again, as [`Self::bind_local`]
    /// does, and records the assignments of the other statements again, as
    /// [`Self::record_assignment`] does, in order, for classifying the block's value outside the
    /// visit of the block. The visit of a block restores the bindings that its `let` statements
    /// replaced when it ends, the visit of a `match` arm, an `if let` branch or a closure restores
    /// the bindings of the names that its pattern or parameters bind, and a block at a `?` or a
    /// `return` is classified before it is visited.
    ///
    /// # Returns
    ///
    /// The bindings that were replaced, for [`Self::restore_replaced_bindings`].
    fn bind_block_lets(&mut self, block: &syn::Block) -> Vec<(String, NameBindings)> {
        let mut replaced: Vec<(String, NameBindings)> = Vec::new();
        for stmt in &block.stmts {
            let syn::Stmt::Local(local) = stmt else {
                let mut assignment_collector = AssignmentCollector {
                    assignments: Vec::new(),
                };
                assignment_collector.visit_stmt(stmt);
                for expr_assign in assignment_collector.assignments {
                    self.record_assignment(expr_assign);
                }
                continue;
            };
            let is_in_place = self
                .in_place_lets
                .contains(&span::start_position(local.let_token.span));
            let local_replaced = self.bind_local(local, is_in_place);
            add_earliest_bindings(&mut replaced, local_replaced);
        }
        replaced
    }

    /// Records the assignment `expr_assign` to a local binding. It keeps a query builder binding
    /// across `query = query.bind(..)`, and a call binding assigned a call of the same callee with
    /// the same error adaptor, as [`CallBinding::is_same_call`] decides, such as the
    /// `result = attempt();` of a retry loop. A binding assigned another value is untraced from
    /// then on: it is bound to no closure, fn path, error, call, task result or operator
    /// expression, and a spawned task's handle no longer traces to its spawn call.
    fn record_assignment(&mut self, expr_assign: &syn::ExprAssign) {
        let syn::Expr::Path(expr_path) = peel_parens(&expr_assign.left) else {
            return;
        };
        let Some(ident) = expr_path.path.get_ident() else {
            return;
        };
        let name = ident.to_string();
        if is_call(&expr_assign.right)
            && let Some(call_binding) = self.call_bindings.get(&name)
            && self
                .let_call_binding(&expr_assign.right)
                .is_some_and(|assigned| call_binding.is_same_call(&assigned))
        {
            return;
        }
        if let Some(origin) = self.value_origins.get_mut(&name) {
            UNTRACED_ORIGIN.clone_into(origin);
        }
        if let Some(builder_type) = self.builder_type(&expr_assign.right) {
            self.builder_bindings.insert(name.clone(), builder_type);
        }
        self.closure_bindings.remove(&name);
        self.fn_path_bindings.remove(&name);
        self.error_bindings.remove(&name);
        self.helper_error_bindings.remove(&name);
        self.unread_builder_bindings.remove(&name);
        self.call_bindings.remove(&name);
        self.scope_result_bindings.remove(&name);
        self.operator_bindings.remove(&name);
        self.sink_bindings.remove(&name);
        self.err_binding_calls.remove(&name);
        if let Some(spawned_task) = self.spawned_bindings.get_mut(&name) {
            spawned_task.task_source = None;
        }
    }

    /// Restores the bindings that [`Self::bind_block_lets`] replaced.
    fn restore_replaced_bindings(&mut self, replaced: Vec<(String, NameBindings)>) {
        for (name, bindings) in replaced.into_iter().rev() {
            self.take_bindings(&name);
            self.restore_bindings(name, bindings);
        }
    }

    /// Classifies a closure that a call runs in place, whose value is the call's value and leaves
    /// the fn at `site`. The closure's body is visited at the current depth, so its `?`, `return`
    /// and anyhow-macro sites leave the fn too, and its value and `return` values are classified at
    /// `site`. The value is a future that the fn runs if `is_future` is set.
    fn classify_in_place_closure(
        &mut self,
        closure: &syn::ExprClosure,
        site: Site,
        is_future: bool,
    ) {
        let bound_names = closure_bound_names(closure, None);
        self.with_bound_names(bound_names, |body_scanner| {
            let outer_return_site = body_scanner.in_place_return_site.replace(site);
            body_scanner.visit_expr(&closure.body);
            if is_future {
                body_scanner.with_value_bindings(&closure.body, |body_scanner| {
                    body_scanner.classify_future(closure_result(closure), site);
                });
            } else {
                body_scanner.classify_fallible(&closure.body, site);
            }
            body_scanner.in_place_return_site = outer_return_site;
        });
    }

    /// # Returns
    ///
    /// The closure that `call` calls by its `let` binding's name, such as `inner(1)` after
    /// `let inner = |x| ..;`, outside nested scopes, or [`None`] if `call` calls no such closure,
    /// or the closure is in a macro body, returns an `Option`, declares a return type that isn't a
    /// `Result`, as [`Self::closure_declares_no_result`] decides, or is async, as
    /// [`is_async_closure`] decides.
    fn called_let_closure(&self, call: &syn::ExprCall) -> Option<&'ast syn::ExprClosure> {
        let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
            return None;
        };
        let name = expr_path.path.get_ident()?.to_string();
        let ClosureBindingKind::Closure { position, .. } = self.closure_bindings.get(&name)?.kind
        else {
            return None;
        };
        if !self.nested_scopes.is_empty() {
            return None;
        }
        let ScopeRef::Closure { closure } = self.scope_index.get(&position).copied()? else {
            return None;
        };
        let is_unwrapped = !closure_returns_option(closure)
            && !self.closure_declares_no_result(closure)
            && !is_async_closure(closure);
        is_unwrapped.then_some(closure)
    }

    /// Classifies `call`, a call of the `let` closure `closure` by name whose value leaves the fn
    /// at `site` and is a future that the fn runs if `is_future` is set, as a closure that runs in
    /// place, which [`Self::classify_in_place_closure`] describes. The closure's obligations are
    /// recorded at the call, as [`Self::exit_anchor`] describes: at the `?` of a [`Site::Try`], or
    /// at the closure's name. The opaque sites that nested scopes record at the call don't count,
    /// as [`Self::let_closure_call_positions`] describes.
    ///
    /// A closure whose exits an earlier call already recorded with an equal [`LetClosureExit`], as
    /// [`Self::unwrapped_let_closures`] describes, records nothing again. A closure being
    /// unwrapped, which a shadowed `let` binding names in its own body, isn't unwrapped again.
    ///
    /// # Returns
    ///
    /// Whether the call is classified, which it is unless the closure is being unwrapped.
    fn classify_let_closure_call(
        &mut self,
        call: &syn::ExprCall,
        closure: &syn::ExprClosure,
        site: Site,
        is_future: bool,
    ) -> bool {
        let position = closure_position(closure);
        if self.unwrapping.contains(&position) {
            return false;
        }
        let call_position = site.position_or(span::start_position(call.func.span()));
        self.let_closure_call_positions.insert(call_position);
        if self
            .opaque_sites
            .get(&call_position)
            .is_some_and(|recorded| recorded.depth > 0)
        {
            self.opaque_sites.remove(&call_position);
        }
        let let_closure_exit = LetClosureExit {
            position,
            exit_adaptor: self.exit_adaptor.clone(),
            binding_mapping: self.binding_mapping.clone(),
            converts: site.is_try(),
            is_future,
            is_unwrapped_value_site: self.unwrapped_value_site == Some(site),
        };
        if !self.unwrapped_let_closures.insert(let_closure_exit) {
            return true;
        }
        self.unwrapping.insert(position);
        let outer_anchor = self.exit_anchor;
        self.exit_anchor = outer_anchor.or(Some(call_position));
        self.classify_in_place_closure(closure, site, is_future);
        self.exit_anchor = outer_anchor;
        self.unwrapping.remove(&position);
        true
    }

    /// Classifies an async block that the fn awaits directly, such as `async { .. }.await`, whose
    /// value leaves the fn at `site`. Like an in-place closure, the block is visited at the current
    /// depth, so its `?` and `return` sites leave the fn too, and its value and `return` values are
    /// classified at `site`.
    ///
    /// The block's literal errors don't count, as [`Self::literal_error_nesting`] describes.
    fn classify_in_place_async(&mut self, expr_async: &syn::ExprAsync, site: Site) {
        let outer_return_site = self.in_place_return_site.replace(site);
        self.literal_error_nesting += 1;
        self.visit_block(&expr_async.block);
        self.classify_block_value(&expr_async.block, site);
        self.literal_error_nesting -= 1;
        self.in_place_return_site = outer_return_site;
    }

    /// Classifies the in-place scope `init` of a `let` binding, such as `async { .. }.await` or
    /// `(|| ..)()`, whose value leaves its scope as `binding_exit` describes, as
    /// [`Self::classify_fallible_value`] does, so that `let f = c(); f.await?` runs the value of
    /// the closure `c` as a future.
    ///
    /// The scope's literal errors don't count, as [`Self::literal_error_nesting`] describes.
    fn classify_in_place_binding(&mut self, init: &syn::Expr, binding_exit: BindingExit) {
        self.literal_error_nesting += 1;
        self.classify_fallible_value(init, binding_exit.site, binding_exit.is_awaited);
        self.literal_error_nesting -= 1;
    }

    /// Classifies a macro whose value leaves the fn at `site`:
    ///
    /// * The arm bodies of a `select!` are classified as the macro's value.
    /// * The futures of a `try_join!` are classified as the calls whose errors leave the fn, as
    ///   futures that the fn runs. The macro awaits an async block among them in place, also behind
    ///   the future wrappers that [`peel_future_wrappers`] peels, as
    ///   [`Self::classify_in_place_async`] describes.
    /// * A `select!` or a `try_join!` whose tokens don't parse is an opaque site at a `?` site, and
    ///   nothing at a tail site.
    /// * A macro that [`Self::macro_callee`] names forwards the macro.
    /// * An anyhow macro gives nothing here, since [`Visit::visit_macro`] records it, and neither
    ///   does any other macro.
    fn classify_macro_value(&mut self, mac: &syn::Macro, site: Site) {
        let macro_kind = macros::kind(mac);
        if !matches!(macro_kind, MacroKind::Select | MacroKind::TryJoin) {
            if let Some(callee) = self.macro_callee(mac) {
                self.record_forward(callee, site, Mapping::Unchanged);
            }
            return;
        }
        let Some(macro_body) = macros::parse_body(mac, macro_kind) else {
            if let Site::Try { question_position } = site {
                let name = expr_text::path_text(&mac.path);
                self.record_opaque(
                    question_position,
                    site,
                    false,
                    format!("`{name}!(..)?` forwards the value of an unscanned `{name}!`"),
                );
            }
            return;
        };
        let values = if macro_kind == MacroKind::Select {
            &macro_body.arm_bodies
        } else {
            &macro_body.exprs
        };
        for value in values {
            match &*peel_future_wrappers(value) {
                syn::Expr::Async(expr_async) if macro_kind == MacroKind::TryJoin => {
                    self.classify_in_place_async(expr_async, site);
                }
                _ if macro_kind == MacroKind::TryJoin => self.classify_future(value, site),
                _ => self.classify_fallible(value, site),
            }
        }
    }

    /// Classifies a fallible method call:
    ///
    /// * `.ok_or(e)` and `.ok_or_else(|| e)` return `e` directly. Their receiver is an `Option`. An
    ///   `e` that a helper builds, such as `|| reader.corrupt(..)` or `|| errors::build(..)` of a
    ///   helper fn that the scan can't resolve, is a `HelperError`, as
    ///   [`Self::record_helper_error`] describes.
    /// * `.map_err(f)` is classified by [`Self::classify_map_err`].
    /// * `.context(..)` and `.with_context(..)` map the receiver's error into `anyhow::Error`. On a
    ///   receiver's callees, as [`Self::adapted_callees`] finds them. On a receiver without one,
    ///   they are an opaque site. On an `Err(..)` that passes on a binding whose forwarding is
    ///   already recorded, they record nothing.
    /// * `.and_then(f)` is classified through its receiver and through `f`.
    /// * `.or_else(f)` replaces the receiver's error, so it is classified through `f` only, whose
    ///   parameter binds the receiver's error, as [`Self::err_param_bindings`] describes.
    /// * Pass-through adaptors such as `.map(..)` are classified through their receiver.
    /// * The receiver of `.map_err(f)`, `.context(..)`, `.with_context(..)` and a pass-through
    ///   adaptor is a future that the fn runs if `is_awaited` is set, as in
    ///   `call().boxed().map_err(Error::Io).await?`.
    /// * `.try_for_each(f)` and `.try_fold(init, f)` are classified through the value of `f`.
    /// * Sink methods such as `.collect()` are classified through the items of their receiver, as
    ///   [`Self::classify_produced_items`] describes.
    /// * Either of them is an opaque site when the scan can't tell where the items come from. An
    ///   awaited `.collect()` with such items, such as `body.collect().await`, forwards the method
    ///   instead, since an iterator's `.collect()` can't be awaited.
    /// * `.clone()` of a call or of a variable bound to one is classified through the call.
    /// * Methods such as `.unwrap_or(..)` are opaque sites when they may return the receiver's
    ///   value, and are classified through their arguments when they may return one, unless they
    ///   are methods of `self` that the file defines, as [`Self::is_own_method_call`] decides. The
    ///   parameter of the first closure of `.map_or_else(..)` binds the receiver's error, as
    ///   [`Self::err_param_bindings`] describes.
    /// * The unknown and value branches of the errors that `.ok_or(..)` and `.ok_or_else(..)`
    ///   return are opaque sites.
    /// * Any other method call forwards the method.
    fn classify_method_call(
        &mut self,
        method_call: &syn::ExprMethodCall,
        operand: &syn::Expr,
        site: Site,
        is_awaited: bool,
    ) {
        let method = method_call.method.to_string();
        let method = method.as_str();
        match method {
            "ok_or" | "ok_or_else" => self.classify_ok_or(method_call, operand, site),
            "map_err" => self.classify_map_err(method_call, operand, site, is_awaited),
            _ if is_context_call(method_call)
                && self.is_forwarded_err_call(&method_call.receiver) => {}
            _ if is_context_call(method_call) => {
                let callees = self.adapted_callees(&method_call.receiver, is_awaited);
                if callees.is_empty() {
                    self.record_opaque_value(operand, site, true);
                }
                for callee in callees {
                    self.record_context_forward(callee, site);
                }
            }
            "and_then" => {
                self.classify_fallible(&method_call.receiver, site);
                self.classify_chained_fn(method_call, operand, site);
            }
            "or_else" => self.classify_chained_fn(method_call, operand, site),
            _ if known_apis::PASS_THROUGH_METHODS.contains(&method) => {
                self.classify_fallible_value(&method_call.receiver, site, is_awaited);
            }
            "try_for_each" | "try_fold" | "try_for_each_concurrent" => {
                let is_future = method == "try_for_each_concurrent";
                let is_classified = method_call.args.last().is_some_and(|callable| {
                    self.classify_callable_value(callable, site, is_future)
                });
                if !is_classified {
                    self.record_opaque_value(operand, site, false);
                }
            }
            _ if known_apis::SINK_METHODS.contains(&method) => {
                if self.classify_produced_items(&method_call.receiver, site, false) {
                    return;
                }
                match self.callee_of(operand) {
                    Some(callee) if is_awaited && method == "collect" => {
                        self.record_forward(callee, site, Mapping::Unchanged);
                    }
                    _ => {
                        self.record_opaque_value(operand, site, false);
                    }
                }
            }
            "clone"
                if method_call.args.is_empty()
                    && let Some(source) = self.forwarding_scrutinee(&method_call.receiver) =>
            {
                self.classify_fallible(source, site);
            }
            _ if is_value_method(method) && !self.is_own_method_call(method_call) => {
                if known_apis::RECEIVER_VALUE_METHODS.contains(&method) {
                    self.record_opaque_value(operand, site, false);
                }
                if known_apis::ARGUMENT_VALUE_METHODS.contains(&method) {
                    for (arg_index, arg) in method_call.args.iter().enumerate() {
                        if !self.classify_passed_callable(method_call, arg_index, site) {
                            self.classify_fallible(arg, site);
                        }
                    }
                }
            }
            _ => {
                if let Some(callee) = self.callee_of(operand) {
                    self.record_forward(callee, site, Mapping::Unchanged);
                }
            }
        }
    }

    /// Classifies `.ok_or(e)` or `.ok_or_else(|| e)`, which return `e` directly, as
    /// [`Self::classify_method_call`] describes. An error that a callable whose body the scan can't
    /// read builds is recorded by [`Self::record_returned_from`]: `e` built by it, as
    /// [`Self::unread_builder`] finds it, also as the value of a closure without parameters, and
    /// the callable passed by name, also by reference, as in `.ok_or_else(&not_found)`.
    fn classify_ok_or(
        &mut self,
        method_call: &syn::ExprMethodCall,
        operand: &syn::Expr,
        site: Site,
    ) {
        let method_position = span::start_position(method_call.method.span());
        let unread_built = match method_call.args.first().map(peel_parens) {
            Some(arg) if method_call.method == "ok_or" => {
                self.unread_builder(arg).map(|builder| (builder, arg))
            }
            Some(syn::Expr::Closure(closure)) if closure.inputs.is_empty() => {
                let value = peel_block_tail(&closure.body);
                self.unread_builder(value).map(|builder| (builder, value))
            }
            Some(arg) => match peel_references(arg) {
                syn::Expr::Path(expr_path) => self
                    .unread_builder_path(&expr_path.path)
                    .map(|builder| (builder, arg)),
                _ => None,
            },
            None => None,
        };
        if let Some((builder, built)) = unread_built {
            self.record_returned_from(builder, built, method_position, site);
            return;
        }
        if method_call.method == "ok_or" {
            let error_set = method_call
                .args
                .first()
                .map_or_else(ErrorSet::unknown, |arg| {
                    self.classify_error(arg, HelperMode::Builder)
                });
            let is_attributed = method_call.args.first().is_some_and(|arg| {
                self.record_helper_error(arg, &error_set, site.is_try(), method_position)
            });
            if self.record_error_set(
                error_set,
                method_position,
                site.is_try(),
                &Mapping::Unchanged,
            ) && !is_attributed
            {
                let origin = method_call
                    .args
                    .first()
                    .map_or_else(|| UNTRACED_ORIGIN.to_owned(), |arg| self.site_origin(arg));
                self.record_opaque(
                    site.position_or(span::start_position(operand.span())),
                    site,
                    true,
                    self.describe(operand, site, &origin),
                );
            }
            return;
        }
        let error_set = match method_call.args.first().map(peel_parens) {
            Some(syn::Expr::Closure(closure))
                if is_literal_or_message(peel_block_tail(&closure.body)) =>
            {
                ErrorSet::literal()
            }
            Some(arg) => match self.classify_mapper(arg, HelperMode::Builder) {
                Mapper::Errors { errors } => ErrorSet {
                    errors,
                    ..ErrorSet::default()
                },
                _ => ErrorSet::unknown(),
            },
            None => ErrorSet::unknown(),
        };
        let is_attributed = match method_call.args.first().map(peel_parens) {
            Some(syn::Expr::Closure(closure)) if closure.inputs.is_empty() => self
                .record_helper_error(
                    peel_block_tail(&closure.body),
                    &error_set,
                    site.is_try(),
                    method_position,
                ),
            _ => false,
        };
        if self.record_error_set(
            error_set,
            method_position,
            site.is_try(),
            &Mapping::Unchanged,
        ) && !is_attributed
        {
            let builder = match method_call.args.first().map(peel_parens) {
                Some(syn::Expr::Closure(_)) => "its closure".to_owned(),
                Some(arg) => expr_text::render(arg)
                    .map_or_else(|| "its argument".to_owned(), |text| format!("`{text}`")),
                None => "its argument".to_owned(),
            };
            self.record_opaque(
                site.position_or(span::start_position(operand.span())),
                site,
                true,
                self.describe(operand, site, &format!("an error that {builder} builds")),
            );
        }
    }

    /// Classifies the fn argument `f` of `method_call`, `.and_then(f)` or `.or_else(f)`, whose
    /// error leaves the fn at `site`:
    ///
    /// * A closure, or the constructor `Ok`, `Some` or `Err`, is classified by
    ///   [`Self::classify_passed_callable`].
    /// * A path to a fn forwards that fn.
    /// * Anything else is an opaque site of the method call `operand`.
    fn classify_chained_fn(
        &mut self,
        method_call: &syn::ExprMethodCall,
        operand: &syn::Expr,
        site: Site,
    ) {
        if self.classify_passed_callable(method_call, 0, site) {
            return;
        }
        let callee = match method_call.args.first().map(peel_references) {
            Some(syn::Expr::Path(expr_path)) => self.path_callee(&expr_path.path, false),
            _ => None,
        };
        if let Some(callee) = callee {
            self.record_forward(callee, site, Mapping::Unchanged);
        } else {
            self.record_opaque_value(operand, site, false);
        }
    }

    /// Classifies the argument at `arg_index` of `method_call`, whose value the method returns, at
    /// `site`, if it is a closure or a constructor passed as a callable:
    ///
    /// * A closure is classified through its body's value, with the origins of its parameters'
    ///   values as [`Self::closure_param_origin`] describes them, and with the error that
    ///   [`Self::err_param_bindings`] finds bound. A parameter that a `let` of the body binds again
    ///   is untraced and binds no error.
    /// * `Ok` and `Some` wrap a value and build no error, so they are no opaque site.
    /// * `Err`, given the receiver's error as `.or_else(Err)` is, forwards the call that
    ///   [`Self::scrutinee_binding`] finds for the receiver, as `|e| Err(e)` does. Without a call,
    ///   it is an opaque site of the receiver's error.
    ///
    /// # Returns
    ///
    /// Whether the argument is a closure or one of these constructors.
    fn classify_passed_callable(
        &mut self,
        method_call: &syn::ExprMethodCall,
        arg_index: usize,
        site: Site,
    ) -> bool {
        let Some(arg) = method_call.args.iter().nth(arg_index) else {
            return false;
        };
        if let syn::Expr::Closure(closure) = peel_references(arg) {
            let rebound_names = let_bound_names(&closure.body);
            let param_origin = self.closure_param_origin(method_call, arg_index);
            let bound_names = closure_bound_names(closure, Some(&param_origin))
                .into_iter()
                .map(|bound_name| {
                    if rebound_names.contains(&bound_name.name) {
                        BoundName {
                            name: bound_name.name,
                            origin: UNTRACED_ORIGIN.to_owned(),
                            task_result: None,
                            call_binding: None,
                        }
                    } else {
                        bound_name
                    }
                })
                .collect();
            let err_bindings = self.err_param_bindings(method_call, arg_index);
            self.with_value_origins(bound_names, |body_scanner| {
                body_scanner.with_err_bindings(err_bindings, false, |body_scanner| {
                    body_scanner.classify_fallible(&closure.body, site);
                });
            });
            return true;
        }
        if is_value_constructor_path(arg) {
            return true;
        }
        if !is_constructor_path(arg, "Err") || !passes_receiver_error(method_call, arg_index) {
            return false;
        }
        if let Some(call_binding) = self.scrutinee_binding(&method_call.receiver) {
            self.record_bound_forward(call_binding, site);
            return true;
        }
        let origin = self.closure_param_origin(method_call, arg_index);
        self.record_opaque(
            site.position_or(span::start_position(arg.span())),
            site,
            true,
            self.describe(arg, site, &origin),
        );
        true
    }

    /// # Returns
    ///
    /// The origin of the values that `method_call` passes to the parameters of the closure that it
    /// takes at `arg_index`, for messages:
    ///
    /// * The receiver's error, as [`passes_receiver_error`] decides, is "the error of" the
    ///   receiver.
    /// * The items of an iterator or a stream that a method such as `.map(..)` takes are "an item
    ///   of" the receiver.
    /// * Any other value is "a value that `receiver.method(..)` passes to its closure".
    fn closure_param_origin(&self, method_call: &syn::ExprMethodCall, arg_index: usize) -> String {
        let method = method_call.method.to_string();
        if passes_receiver_error(method_call, arg_index) {
            return match peel_references(&method_call.receiver) {
                syn::Expr::Path(expr_path) if expr_path.path.get_ident().is_some() => {
                    format!("the error of {}", self.origin_of(&method_call.receiver))
                }
                receiver => expr_text::render(receiver).map_or_else(
                    || format!("the error that `.{method}(..)` passes to its closure"),
                    |text| format!("the error of `{text}`"),
                ),
            };
        }
        if known_apis::ITEM_METHODS.contains(&method.as_str()) {
            return format!("an item of {}", self.origin_of(&method_call.receiver));
        }
        expr_text::render(&method_call.receiver).map_or_else(
            || format!("a value that `.{method}(..)` passes to its closure"),
            |text| format!("a value that `{text}.{method}(..)` passes to its closure"),
        )
    }

    /// Classifies `receiver.map_err(f)` by the receiver's callee and by what `f` does:
    ///
    /// * The receiver's callee is forwarded as [`Self::record_mapped_forward`] describes. A
    ///   receiver that is a variable bound to a call gives the call's callee, and an identity then
    ///   forwards the call mapped as the binding maps it. The receiver is a future that the fn runs
    ///   if `is_awaited` is set. An `.and_then(f)` chain forwards the callees of both of its sides,
    ///   as [`Self::and_then_callees`] finds them.
    /// * Without a callee (the receiver is any other variable), constructed errors are returned
    ///   directly, and a conversion or an unknown mapper is an opaque site of the method call
    ///   `operand`. A pass-through helper returns the errors it builds directly, and its error
    ///   parameter passed on is an opaque site too. So does a mapper with more than one target, for
    ///   its errors that the scan can't name. A conversion of an `Err(..)` value, as in
    ///   `Err(e).map_err(Into::into)?`, returns the errors of the `Err(..)` as
    ///   [`Self::classify_fallible`] finds them.
    fn classify_map_err(
        &mut self,
        method_call: &syn::ExprMethodCall,
        operand: &syn::Expr,
        site: Site,
        is_awaited: bool,
    ) {
        let mapper = self.map_err_mapper(method_call);
        let and_then_callees = self.and_then_callees(&method_call.receiver);
        if let Some(callees) = &and_then_callees
            && !callees.is_empty()
        {
            for callee in callees.iter().cloned() {
                self.record_mapped_forward(callee, mapper.clone(), site);
            }
            return;
        }
        let callee = match and_then_callees {
            Some(_) => None,
            None => self.callee_in(&method_call.receiver, is_awaited),
        };
        let method_position = span::start_position(method_call.method.span());
        if callee.is_none()
            && let Some(call_binding) = self.bound_call(&method_call.receiver, is_awaited)
        {
            match mapper {
                Mapper::Identity => self.record_bound_forward(call_binding, site),
                mapper => self.record_mapped_forward(call_binding.callee, mapper, site),
            }
            return;
        }
        match (callee, mapper) {
            (Some(callee), mapper) => self.record_mapped_forward(callee, mapper, site),
            (None, Mapper::Identity | Mapper::Conversion { .. })
                if is_err_value(&method_call.receiver) =>
            {
                self.classify_fallible(&method_call.receiver, site);
            }
            (None, Mapper::Identity | Mapper::Conversion { .. } | Mapper::Unknown { .. }) => {
                self.record_opaque_value(operand, site, true);
            }
            (None, Mapper::Errors { errors }) => {
                self.record_built_errors(errors, site.position_or(method_position), site);
            }
            (None, Mapper::PassThrough { built }) => {
                self.record_built_errors(built, site.position_or(method_position), site);
                self.record_opaque_value(operand, site, true);
            }
            (None, Mapper::Several { built, has_unnamed }) => {
                self.record_built_errors(built, site.position_or(method_position), site);
                if has_unnamed {
                    self.record_opaque_value(operand, site, true);
                }
            }
        }
    }

    /// Records the obligation of a call to `callee` whose error leaves the fn at `site` through
    /// `.map_err(f)`, where `mapper` tells what `f` does:
    ///
    /// * An identity forwards the callee, and a conversion forwards it converted into the type it
    ///   converts into.
    /// * A constructor maps the callee's error into the errors it builds, an `Either`.
    /// * A mapper with more than one target forwards the callee mapped in [`Mapping::Several`]
    ///   ways.
    /// * A pass-through helper forwards the callee, and returns the errors it builds directly.
    /// * An unknown mapper maps it into something unknown, an `EitherUnknown`, as
    ///   [`Self::record_either_unknown`] records it.
    fn record_mapped_forward(&mut self, callee: Callee, mapper: Mapper, site: Site) {
        match mapper {
            Mapper::Identity => self.record_forward(callee, site, Mapping::Unchanged),
            Mapper::Conversion { target } => {
                self.record_forward(callee, site, Mapping::Converted { target });
            }
            Mapper::Errors { errors } => {
                let kind = ObligationKind::Either {
                    callee: callee.spellings,
                    errors: self.convert_mapped(errors, site.is_try()),
                };
                let position = site.position_or(callee.position);
                self.record_call(kind, position, &callee.passed_scopes, site, false);
            }
            Mapper::Several { built, has_unnamed } => {
                let kind = ObligationKind::Forward {
                    callee: callee.spellings,
                    mapping: Mapping::Several {
                        built: self.convert_mapped(built, site.is_try()),
                        has_unnamed,
                    },
                };
                let position = site.position_or(callee.position);
                self.record_call(kind, position, &callee.passed_scopes, site, false);
            }
            Mapper::PassThrough { built } => {
                let position = site.position_or(callee.position);
                self.record_forward(callee, site, Mapping::Unchanged);
                self.record_built_errors(built, position, site);
            }
            Mapper::Unknown { description } => {
                self.record_either_unknown(callee, description, site);
            }
        }
    }

    /// Records `built`, the errors that a pass-through helper builds, as `Direct` errors at
    /// `position`, converted into the fn's own error type if `site` is a `?`.
    fn record_built_errors(&mut self, built: Vec<Spellings>, position: Position, site: Site) {
        for error in self.convert(built, site.is_try()) {
            self.record(
                ObligationKind::Direct {
                    error,
                    mapping: Mapping::Unchanged,
                },
                position,
                false,
            );
        }
    }

    /// Records the obligation of a call to `callee` whose error leaves the fn at `site` wrapped in
    /// an anyhow context, also for a possibly recursive call.
    fn record_context_forward(&mut self, callee: Callee, site: Site) {
        let position = site.position_or(callee.position);
        let kind = ObligationKind::Forward {
            callee: callee.spellings,
            mapping: Mapping::Context,
        };
        self.record_call(kind, position, &callee.passed_scopes, site, false);
    }

    /// Records the obligation of the bound call `call_binding` whose error leaves the fn at `site`,
    /// mapped by the binding's adaptor.
    fn record_bound_forward(&mut self, call_binding: CallBinding, site: Site) {
        let CallBinding {
            callee, adaptor, ..
        } = call_binding;
        match adaptor {
            BoundAdaptor::None => self.record_forward(callee, site, Mapping::Unchanged),
            BoundAdaptor::MapErr { mapper } => self.record_mapped_forward(callee, mapper, site),
            BoundAdaptor::Context => self.record_context_forward(callee, site),
        }
    }

    /// # Returns
    ///
    /// How the argument of `method_call`, a `.map_err(..)`, transforms an error.
    fn map_err_mapper(&self, method_call: &syn::ExprMethodCall) -> Mapper {
        method_call.args.first().map_or_else(
            || Mapper::Unknown {
                description: "an unparsable mapper".to_owned(),
            },
            |arg| self.classify_mapper(arg, HelperMode::Mapper),
        )
    }

    /// # Returns
    ///
    /// The binding of the call `expr`, as [`Self::call_binding_in`] finds it where `expr` isn't
    /// known to be a future that the fn runs.
    fn call_binding_of(&self, expr: &syn::Expr) -> Option<CallBinding> {
        self.call_binding_in(expr, false)
    }

    /// # Returns
    ///
    /// The binding of the call `expr`, which is a future that the fn runs if `is_future` is set,
    /// with its callee as [`Self::callee_in`] finds it and its error adaptor as
    /// [`Self::bound_adaptor`] finds it, or [`None`] if the scan can't name its callee.
    fn call_binding_in(&self, expr: &syn::Expr, is_future: bool) -> Option<CallBinding> {
        let callee = self.callee_in(expr, is_future)?;
        Some(CallBinding {
            callee,
            adaptor: self.bound_adaptor(expr, is_future),
            unawaited: None,
        })
    }

    /// # Returns
    ///
    /// The binding of `init`, the initializer of a `let`, if it is a call: the binding of the call
    /// as a future that the fn runs, as [`Self::call_binding_in`] finds it, with the binding of a
    /// use that doesn't run it as a future, as [`Self::with_unawaited_binding`] adds it, or
    /// [`None`] if the scan can't name its callee.
    fn let_call_binding(&self, init: &syn::Expr) -> Option<CallBinding> {
        let call_binding = self.call_binding_in(init, true)?;
        Some(self.with_unawaited_binding(call_binding, init))
    }

    /// # Returns
    ///
    /// `call_binding`, the binding of the future that `init`, the initializer of a `let`, wraps,
    /// with [`CallBinding::unawaited`] set to the binding of `init` as a call that isn't a future,
    /// if `init` isn't awaited and, under error adaptors, is a call of a wrapper method, as
    /// [`is_future_wrapper_method_call`] matches it, such as `x.boxed()`, or a call of a closure
    /// whose value may be one, as [`Self::is_closure_call`] decides, or else cleared.
    fn with_unawaited_binding(&self, call_binding: CallBinding, init: &syn::Expr) -> CallBinding {
        let PeeledErrorAdaptors {
            expr: adapted,
            is_awaited,
        } = peel_awaited_error_adaptors(init);
        let unawaited = if !is_awaited
            && (is_future_wrapper_method_call(adapted) || self.is_closure_call(adapted))
        {
            self.call_binding_of(init).map(Box::new)
        } else {
            None
        };
        CallBinding {
            unawaited,
            ..call_binding
        }
    }

    /// # Returns
    ///
    /// Whether `expr`, after peeling parentheses, calls a closure: one that runs in place, as
    /// [`in_place_closure`] finds it, or a `let` closure binding by name.
    fn is_closure_call(&self, expr: &syn::Expr) -> bool {
        let syn::Expr::Call(call) = peel_parens(expr) else {
            return false;
        };
        in_place_closure(call).is_some()
            || matches!(
                peel_parens(&call.func),
                syn::Expr::Path(expr_path) if expr_path.path.get_ident().is_some_and(
                    |ident| self.closure_bindings.contains_key(&ident.to_string())
                )
            )
    }

    /// # Returns
    ///
    /// The error adaptor of the call `expr`, which is a future that the fn runs if `is_future` is
    /// set: its outermost `.map_err(..)`, `.context(..)` or `.with_context(..)`, after peeling
    /// `.await`, parentheses, the pass-through adaptors such as `.map(..)` and the future wrappers
    /// that [`wrapped_future`] finds.
    fn bound_adaptor(&self, expr: &syn::Expr, is_future: bool) -> BoundAdaptor {
        let is_future = is_future || matches!(peel_parens(expr), syn::Expr::Await(_));
        let peeled = peel_await_and_parens(expr);
        if let Some(wrapped) = wrapped_future(peeled, is_future) {
            return self.bound_adaptor(&wrapped, true);
        }
        let syn::Expr::MethodCall(method_call) = peeled else {
            return BoundAdaptor::None;
        };
        if method_call.method == "map_err" {
            return BoundAdaptor::MapErr {
                mapper: self.map_err_mapper(method_call),
            };
        }
        if is_context_call(method_call) {
            return BoundAdaptor::Context;
        }
        if !known_apis::PASS_THROUGH_METHODS.contains(&method_call.method.to_string().as_str()) {
            return BoundAdaptor::None;
        }
        self.bound_adaptor(&method_call.receiver, is_future)
    }

    /// # Returns
    ///
    /// The callees whose errors an error adaptor on `receiver` maps: those of both sides of an
    /// `.and_then(f)` chain, as [`Self::and_then_callees`] finds them, or else the callee of
    /// `receiver` or of the call that `receiver` is a variable bound to, where `receiver` is a
    /// future that the fn runs if `is_future` is set.
    fn adapted_callees(&self, receiver: &syn::Expr, is_future: bool) -> Vec<Callee> {
        if let Some(callees) = self.and_then_callees(receiver) {
            return callees;
        }
        self.callee_in(receiver, is_future)
            .or_else(|| {
                self.bound_call(receiver, is_future)
                    .map(|call_binding| call_binding.callee)
            })
            .into_iter()
            .collect()
    }

    /// # Returns
    ///
    /// The callees of both sides of `expr` if it is an `.and_then(f)` chain, after peeling the
    /// error adaptors that [`peel_error_adaptors`] peels: the receiver's, as
    /// [`Self::adapted_callees`] finds them, and the callee of `f`'s value or of the fn path `f`.
    /// It is [`None`] if `expr` isn't such a chain.
    fn and_then_callees(&self, expr: &syn::Expr) -> Option<Vec<Callee>> {
        let syn::Expr::MethodCall(method_call) = peel_error_adaptors(expr) else {
            return None;
        };
        if method_call.method != "and_then" {
            return None;
        }
        let mut callees = self.adapted_callees(&method_call.receiver, false);
        let chained = match method_call.args.first().map(peel_references) {
            Some(syn::Expr::Closure(closure)) => self.callee_of(closure_result(closure)),
            Some(syn::Expr::Path(expr_path)) => self.path_callee(&expr_path.path, false),
            _ => None,
        };
        callees.extend(chained);
        Some(callees)
    }

    /// # Returns
    ///
    /// The binding of `expr` if it is a variable bound to a call, after peeling the error adaptors
    /// that [`peel_error_adaptors`] peels, both around and inside the future wrappers that
    /// [`peel_future_wrappers`] peels, or [`None`] otherwise. The binding is resolved as
    /// [`CallBinding::resolve`] resolves it, for a future that the fn runs if `is_future` is set,
    /// an adaptor peels a `.await` or a wrapper is peeled. A wrapper method, as
    /// [`is_future_wrapper_method_call`] matches it, is peeled only around such a future.
    fn bound_call(&self, expr: &syn::Expr, is_future: bool) -> Option<CallBinding> {
        let PeeledErrorAdaptors {
            expr: adapted,
            is_awaited,
        } = peel_awaited_error_adaptors(expr);
        let is_future = is_future || is_awaited;
        let is_wrapped = future_wrapper_operand(adapted).is_some()
            && (is_future || !is_future_wrapper_method_call(adapted));
        let unwrapped = if is_wrapped {
            peel_future_wrappers(adapted)
        } else {
            Cow::Borrowed(adapted)
        };
        let syn::Expr::Path(expr_path) = peel_error_adaptors(&unwrapped) else {
            return None;
        };
        let ident = expr_path.path.get_ident()?;
        let call_binding = self.call_bindings.get(&ident.to_string())?;
        Some(call_binding.clone().resolve(is_future || is_wrapped))
    }

    /// Classifies the value of `inner?`, the expression `expr` whose value leaves the fn at `site`:
    /// the operand of an outer `?`, or a tail or `return` value, such as `return x?`, whose value
    /// is the `Result` inside `x`. It forwards the timed-out call when `inner` runs `timeout(_, x)`
    /// or `timeout_at(_, x)`, as [`timed_out_future`] finds it, also run by `block_on(..)`, such as
    /// `rt.block_on(timeout(d, f))`, or else when `inner`'s chain starts with such a call, also
    /// behind future wrappers, as [`chain_root`] finds it. It runs `x` in place, as
    /// [`Self::classify_in_place_async`] describes, when it is an async block, also behind a future
    /// wrapper, as [`run_async_block`] finds it. It is an opaque site otherwise, unless `inner` is
    /// an `Err(..)` value, which diverges at the inner `?` and so leaves no `Result` to return. The
    /// result of a traced task, which [`Self::classify_fallible`] classifies before, is never such
    /// an opaque site.
    fn classify_inner_try(&mut self, expr: &syn::Expr, inner_try: &syn::ExprTry, site: Site) {
        let root = chain_root(&inner_try.expr);
        let timed_out_call = timed_out_future(&inner_try.expr).or_else(|| match &*root {
            syn::Expr::Call(call)
                if call_path_last(call)
                    .is_some_and(|last| last == "timeout" || last == "timeout_at") =>
            {
                call.args.iter().nth(1).map(Cow::Borrowed)
            }
            _ => None,
        });
        let timed_out_call = timed_out_call.as_deref();
        if let Some(expr_async) = timed_out_call.and_then(run_async_block) {
            self.classify_in_place_async(&expr_async, site);
            return;
        }
        if let Some(callee) = timed_out_call.and_then(|future| self.callee_in(future, true)) {
            self.record_forward(callee, site, Mapping::Unchanged);
            return;
        }
        if is_err_value(&inner_try.expr) {
            return;
        }
        let mut joined = &*inner_try.expr;
        while let syn::Expr::MethodCall(method_call) = peel_parens(joined)
            && is_error_adaptor_call(method_call)
        {
            joined = &method_call.receiver;
        }
        let is_join_result = is_awaited_spawn(joined)
            || matches!(
                peel_await_and_parens(joined),
                syn::Expr::Path(expr_path) if expr_path.path.get_ident().is_some_and(
                    |ident| self.spawned_bindings.contains_key(&ident.to_string())
                )
            );
        let origin = if is_join_result {
            "the error that the task itself returns".to_owned()
        } else {
            format!("the error inside {}", self.origin_of(&inner_try.expr))
        };
        let position = site.position_or(span::start_position(expr.span()));
        self.record_opaque(position, site, false, self.describe(expr, site, &origin));
    }

    /// # Returns
    ///
    /// The callee of `expr`, as [`Self::callee_in`] finds it where `expr` isn't known to be a
    /// future that the fn runs.
    fn callee_of(&self, expr: &syn::Expr) -> Option<Callee> {
        self.callee_in(expr, false)
    }

    /// Finds the callee of a call, a method call or a macro, after peeling `.await`, parentheses
    /// and the adaptors that [`peel_error_adaptors`] peels. `expr` is a future that the fn runs if
    /// `is_future` is set or a `.await` is peeled.
    ///
    /// * The receiver of an adaptor gives the callee, so `load(key).context(..)` and
    ///   `load(key).map_err(Error::Wrap)` give the callee of `load`.
    /// * A future wrapper, as [`wrapped_future`] finds it, gives the callee of the future it wraps,
    ///   or of a callable parameter it wraps, so `Box::pin(load(key))` gives the callee of `load`.
    ///   It gives [`None`] for any other value, such as a variable bound to a call, which callers
    ///   find through [`Self::bound_call`], and for an async block of the body, as an async block
    ///   without the wrapper does. A wrapper method, such as `x.boxed()`, is one only in a future,
    ///   so `self.builder().boxed()` gives `boxed` where it isn't awaited.
    /// * A call to a path gives the callee of [`Self::path_callee`].
    /// * A method call gives its method name. On a query builder that [`Self::builder_type`] names,
    ///   the name is qualified by the builder's type, such as `QueryAs::fetch_all`. The earlier
    ///   method calls of its chain are alternative spellings, so `find(..).with_options(..)` is
    ///   spelled `with_options` and `find`. A call at the chain's root, such as
    ///   `SpiderClient::builder(..)` in `SpiderClient::builder(..).connect()`, is not. A possibly
    ///   recursive `self.name(..)` call, as [`Self::self_call_recursion`] decides, is spelled
    ///   `Self::name` instead.
    /// * `block_on(x)` and `.block_on(x)` give the callee of `x`, a future that the fn runs.
    /// * `Err(binding)` of an enclosing `Err(binding)` pattern gives the callee whose error the
    ///   pattern binds, so `Err(e).context(..)` in an arm of `match load()` gives the callee of
    ///   `load`.
    /// * A call that runs a closure in place, as [`in_place_closure`] finds it, gives the callee of
    ///   the closure's value, so `std::thread::scope(|_| load())` gives the callee of `load`. The
    ///   value is a future that the fn runs if the call is.
    /// * A call that passes closures or async blocks is completed by [`Self::with_passed_scopes`],
    ///   which [`runs_passed_scopes`] tells whether the call runs them.
    /// * A macro gives the callee of [`Self::macro_callee`].
    ///
    /// # Returns
    ///
    /// The callee, or [`None`] if `expr` isn't a call, calls something other than a path (such as a
    /// field), calls a value method such as `.expect(..)`, runs a closure in place whose value has
    /// no callee, wraps a future that has no callee, such as an async block of the body or a
    /// variable bound to a call, or is a macro that [`Self::macro_callee`] doesn't name.
    fn callee_in(&self, expr: &syn::Expr, is_future: bool) -> Option<Callee> {
        let PeeledErrorAdaptors {
            expr: peeled,
            is_awaited,
        } = peel_awaited_error_adaptors(expr);
        if passed_async_block(peeled).is_some() {
            return None;
        }
        if let Some(wrapped) = wrapped_future(peeled, is_future || is_awaited) {
            return match &*wrapped {
                syn::Expr::Path(expr_path) => self.callable_param_callee(&expr_path.path),
                other => self.callee_in(other, true),
            };
        }
        match peeled {
            syn::Expr::Call(call) => {
                if is_err_call(call) {
                    return self.err_binding_callee_of(call.args.first()?);
                }
                if let Some(closure) = in_place_closure(call) {
                    return self.callee_in(peel_block_tail(&closure.body), is_future || is_awaited);
                }
                let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
                    return None;
                };
                if expr_path
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "block_on")
                    && let Some(future) = call.args.last()
                {
                    return self.callee_in(future, true);
                }
                let mut callee = self.path_callee(&expr_path.path, is_future || is_awaited)?;
                if expr_path
                    .qself
                    .as_ref()
                    .is_some_and(|qself| qself.position == 0)
                {
                    for callee_path in &mut callee.spellings.paths {
                        callee_path.form = CallForm::Generic;
                        callee_path.is_rooted = false;
                    }
                }
                let runs_scopes = call_path_last(call)
                    .is_some_and(|last| runs_passed_scopes(&last, false, call.args.len()));
                Some(self.with_passed_scopes(callee, &call.args, runs_scopes))
            }
            syn::Expr::Macro(expr_macro) => self.macro_callee(&expr_macro.mac),
            syn::Expr::MethodCall(method_call) => {
                let method = method_call.method.to_string();
                if method == "block_on" && method_call.args.len() == 1 {
                    return method_call
                        .args
                        .first()
                        .and_then(|future| self.callee_in(future, true));
                }
                if is_value_method(&method) && !self.is_own_method_call(method_call) {
                    return None;
                }
                let recursion = if method == self.fn_item.name
                    && is_ident_path(peel_parens(&method_call.receiver), "self")
                {
                    self.self_call_recursion(None)
                } else {
                    Recursion::No
                };
                let is_on_self = is_ident_path(peel_parens(&method_call.receiver), "self");
                let spellings = self.method_call_spellings(method_call, recursion)?;
                let declared_return = if is_on_self {
                    self.self_method_return(&method, is_future || is_awaited)
                } else {
                    DeclaredReturn::Unknown
                };
                let callee = Callee {
                    spellings,
                    position: span::start_position(method_call.method.span()),
                    recursion,
                    passed_scopes: Vec::new(),
                    declared_return,
                };
                let runs_scopes = runs_passed_scopes(&method, true, method_call.args.len());
                Some(self.with_passed_scopes(callee, &method_call.args, runs_scopes))
            }
            _ => None,
        }
    }

    /// Spells the callee of `method_call`, whose recursion is `recursion`:
    ///
    /// * A possibly recursive `self.name(..)` call, as [`Self::self_call_recursion`] decides, is
    ///   spelled `Self::name`, an `OwnMethod`.
    /// * A method of a query builder qualified by [`Self::method_path`] is a `Path`.
    /// * A method of `self` is an `OwnMethod` if the file defines it for the fn's own type, as
    ///   [`Self::is_own_method_call`] decides, and a `SelfMethod` otherwise.
    /// * A method of any other receiver is a `Method`, and so are the earlier method calls of its
    ///   chain, which are alternative spellings.
    ///
    /// # Returns
    ///
    /// The spellings, or [`None`] if `Self::name` isn't a path.
    fn method_call_spellings(
        &self,
        method_call: &syn::ExprMethodCall,
        recursion: Recursion,
    ) -> Option<CalleeSpellings> {
        let method = method_call.method.to_string();
        if recursion == Recursion::Possible {
            return Some(CalleeSpellings::new(CalleePath {
                path: SymbolPath::parse(&format!("Self::{method}"))?,
                form: CallForm::OwnMethod,
                is_rooted: false,
            }));
        }
        let path = self.method_path(method_call);
        let form = if path.len() > 1 {
            CallForm::Path
        } else if !is_ident_path(peel_parens(&method_call.receiver), "self") {
            CallForm::Method
        } else if self.is_own_method_call(method_call) {
            CallForm::OwnMethod
        } else {
            CallForm::SelfMethod
        };
        let mut spellings = CalleeSpellings::new(CalleePath {
            path,
            form,
            is_rooted: false,
        });
        for chain_method in chain_methods(&method_call.receiver) {
            spellings.push(CalleePath {
                path: chain_method,
                form: CallForm::Method,
                is_rooted: false,
            });
        }
        Some(spellings)
    }

    /// # Returns
    ///
    /// The callee of the macro `mac`, spelled as its path with `!`, such as `write!`, or [`None`]
    /// if `mac` is a macro that the scan handles in its own way: an anyhow macro, `select!`,
    /// `try_join!`, a generator macro, a pattern-taking macro or a diverging macro.
    fn macro_callee(&self, mac: &syn::Macro) -> Option<Callee> {
        if macros::kind(mac) != MacroKind::Other {
            return None;
        }
        let symbol_path = SymbolPath::from_macro_path(&mac.path)?;
        let last_segment = mac.path.segments.last()?;
        Some(Callee {
            spellings: CalleeSpellings::new(CalleePath {
                path: self.fn_item.scope.normalize(symbol_path),
                form: CallForm::Path,
                is_rooted: is_rooted_syn_path(&mac.path),
            }),
            position: span::start_position(last_segment.ident.span()),
            recursion: Recursion::No,
            passed_scopes: Vec::new(),
            declared_return: DeclaredReturn::Unknown,
        })
    }

    /// # Returns
    ///
    /// Whether `method_call` calls a method of `self` that the file defines in an impl or a trait
    /// of the scanned fn's own type, such as `self.expect(..)` of a parser with its own `expect`.
    fn is_own_method_call(&self, method_call: &syn::ExprMethodCall) -> bool {
        is_ident_path(peel_parens(&method_call.receiver), "self")
            && self
                .file_index
                .helper_fns(&method_call.method.to_string())
                .iter()
                .any(|helper_fn| {
                    helper_fn
                        .owner
                        .is_some_and(|owner| self.fn_item.scope.is_self_name(&owner.to_string()))
                })
    }

    /// Completes the callee of a call with its passed scopes, if `runs_scopes` is set: the closures
    /// and async blocks passed to it, also behind a future wrapper, as [`passed_scope_position`]
    /// finds them, and the closures that a `let` closure binding passed by name binds, also behind
    /// a future wrapper.
    ///
    /// # Returns
    ///
    /// The completed callee.
    fn with_passed_scopes(
        &self,
        mut callee: Callee,
        args: &syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
        runs_scopes: bool,
    ) -> Callee {
        if !runs_scopes {
            return callee;
        }
        for arg in args {
            if let Some(position) = passed_scope_position(arg) {
                callee.passed_scopes.push(PassedScope {
                    position,
                    is_named: false,
                });
            } else if let Some(ClosureBinding {
                kind: ClosureBindingKind::Closure { position, .. },
                ..
            }) = self.named_closure_binding(arg)
            {
                callee.passed_scopes.push(PassedScope {
                    position: *position,
                    is_named: true,
                });
            }
        }
        callee
    }

    /// # Returns
    ///
    /// The `let` closure binding that `expr` names, after peeling references and the future
    /// wrappers that [`peel_borrowed_future_wrappers`] peels, or [`None`] if it names none.
    fn named_closure_binding(&self, expr: &syn::Expr) -> Option<&ClosureBinding> {
        let unwrapped = peel_borrowed_future_wrappers(peel_references(expr));
        let syn::Expr::Path(expr_path) = unwrapped else {
            return None;
        };
        self.closure_bindings
            .get(&expr_path.path.get_ident()?.to_string())
    }

    /// Names what a spawned task runs when the spawn call passes it by name.
    ///
    /// # Returns
    ///
    /// The callee of `expr` if it is a path to a fn: a qualified path whose last segment isn't in
    /// upper camel case, such as `Self::init`, or the name of a free fn of the file that
    /// [`Self::free_fns`] finds, or of a callable parameter. A reference to such a path counts too.
    fn callable_path(&self, expr: &syn::Expr) -> Option<Callee> {
        let syn::Expr::Path(expr_path) = peel_references(expr) else {
            return None;
        };
        let symbol_path = self.symbol(&expr_path.path)?;
        let name = symbol_path.last();
        let is_callable = !is_upper_camel_case(name)
            && (symbol_path.qualifier().is_some()
                || !self.free_fns(name).is_empty()
                || self
                    .fn_item
                    .callable_params
                    .iter()
                    .any(|param| param == name));
        if is_callable {
            self.path_callee(&expr_path.path, false)
        } else {
            None
        }
    }

    /// Finds the errors that a value built in place returns, without counting calls:
    ///
    /// * `Err(e)` returns the errors of `e`.
    /// * `.ok_or(e)`, `.ok_or_else(f)` and `.map_err(f)` return the errors `e` or `f` builds.
    /// * Blocks, `if` and `match` return the errors of their branches.
    ///
    /// # Returns
    ///
    /// The errors of `expr`.
    fn value_errors(&self, expr: &syn::Expr) -> ErrorSet {
        let operand = peel_await_and_parens(expr);
        if let Some(converted) = conversion_operand(operand) {
            return self.value_errors(converted);
        }
        match operand {
            syn::Expr::Call(call) if is_err_call(call) => {
                call.args.first().map_or_else(ErrorSet::value, |arg| {
                    self.classify_error(arg, HelperMode::Builder)
                })
            }
            syn::Expr::MethodCall(method_call) => {
                let Some(arg) = method_call.args.first() else {
                    return ErrorSet::default();
                };
                let mode = match method_call.method.to_string().as_str() {
                    "ok_or" => return self.classify_error(arg, HelperMode::Builder),
                    "ok_or_else" => HelperMode::Builder,
                    "map_err" => HelperMode::Mapper,
                    _ => return ErrorSet::default(),
                };
                match self.classify_mapper(arg, mode) {
                    Mapper::Errors { errors } | Mapper::PassThrough { built: errors } => ErrorSet {
                        errors,
                        ..ErrorSet::default()
                    },
                    Mapper::Several { built, has_unnamed } => ErrorSet {
                        errors: built,
                        has_unknown: has_unnamed,
                        ..ErrorSet::default()
                    },
                    Mapper::Identity | Mapper::Conversion { .. } => ErrorSet::default(),
                    Mapper::Unknown { .. } => ErrorSet::unknown(),
                }
            }
            syn::Expr::Block(expr_block) => self.block_value_errors(&expr_block.block),
            syn::Expr::Unsafe(expr_unsafe) => self.block_value_errors(&expr_unsafe.block),
            syn::Expr::If(expr_if) => {
                let mut error_set = self.block_value_errors(&expr_if.then_branch);
                if let Some((_, else_branch)) = &expr_if.else_branch {
                    error_set.union(self.value_errors(else_branch));
                }
                error_set
            }
            syn::Expr::Match(expr_match) => {
                let mut error_set = ErrorSet::default();
                for arm in &expr_match.arms {
                    error_set.union(self.value_errors(&arm.body));
                }
                error_set
            }
            _ => ErrorSet::default(),
        }
    }

    /// # Returns
    ///
    /// The errors that the tail expression of `block` returns, as [`Self::value_errors`] finds
    /// them.
    fn block_value_errors(&self, block: &syn::Block) -> ErrorSet {
        blocks::tail(block).map_or_else(ErrorSet::default, |tail| self.value_errors(tail))
    }

    /// Classifies the items of an iterator or stream whose results a sink such as `.collect()` or
    /// `try_join_all(..)` gathers, at `site`. The receiver chain of `items` is walked back past
    /// adaptors that keep the items, such as `.filter(..)`, to the adaptor that produces them, such
    /// as `.map(f)`, whose callable is classified by [`Self::classify_callable_value`]. The items
    /// are futures that the fn runs if `are_futures` is set, as for `try_join_all(..)`, if the walk
    /// passes `.buffered(..)` or `.buffer_unordered(..)`, or if the adaptor is a stream's
    /// `.then(f)` or `.and_then(f)`.
    ///
    /// # Returns
    ///
    /// Whether the items were classified.
    fn classify_produced_items(
        &mut self,
        items: &syn::Expr,
        site: Site,
        mut are_futures: bool,
    ) -> bool {
        let mut expr = items;
        loop {
            let syn::Expr::MethodCall(method_call) = peel_await_and_parens(expr) else {
                return false;
            };
            let method = method_call.method.to_string();
            if known_apis::ITEM_PRODUCING_METHODS.contains(&method.as_str()) {
                let is_future = are_futures || matches!(method.as_str(), "then" | "and_then");
                return method_call.args.last().is_some_and(|callable| {
                    self.classify_callable_value(callable, site, is_future)
                });
            }
            if !known_apis::ITEM_KEEPING_METHODS.contains(&method.as_str()) {
                return false;
            }
            are_futures |= matches!(method.as_str(), "buffered" | "buffer_unordered");
            expr = &method_call.receiver;
        }
    }

    /// Classifies the value of a callable whose result leaves the fn at `site`, which is a future
    /// that the fn runs if `is_future` is set:
    ///
    /// * A closure's value and its `return` expressions are classified by
    ///   [`Self::classify_fallible_value`].
    /// * A path whose last segment isn't in upper camel case forwards that fn. In a callable's
    ///   position, even a name that the file doesn't declare, such as `.map(parse)`, is a fn.
    ///
    /// # Returns
    ///
    /// Whether `callable` is a closure or a callable path.
    fn classify_callable_value(
        &mut self,
        callable: &syn::Expr,
        site: Site,
        is_future: bool,
    ) -> bool {
        if let syn::Expr::Closure(closure) = peel_references(callable) {
            let mut exit_collector = ExitCollector::default();
            match peel_parens(&closure.body) {
                syn::Expr::Async(expr_async) => exit_collector.visit_block(&expr_async.block),
                body => exit_collector.visit_expr(body),
            }
            self.with_value_bindings(&closure.body, |body_scanner| {
                body_scanner.classify_fallible_value(closure_result(closure), site, is_future);
                for returned in exit_collector.returned {
                    body_scanner.classify_fallible_value(returned, site, is_future);
                }
            });
            return true;
        }
        let callee =
            match peel_references(callable) {
                syn::Expr::Path(expr_path)
                    if expr_path.path.segments.last().is_some_and(|segment| {
                        !is_upper_camel_case(&segment.ident.to_string())
                    }) =>
                {
                    self.path_callee(&expr_path.path, false)
                }
                _ => None,
            };
        let Some(callee) = callee else {
            return false;
        };
        self.record_forward(callee, site, Mapping::Unchanged);
        true
    }

    /// # Returns
    ///
    /// The path of a method call's method: its name, qualified by the receiver's type if
    /// [`Self::builder_type`] names it.
    fn method_path(&self, method_call: &syn::ExprMethodCall) -> SymbolPath {
        let method = method_call.method.to_string();
        self.builder_type(&method_call.receiver)
            .and_then(|builder_type| SymbolPath::parse(&format!("{builder_type}::{method}")))
            .unwrap_or_else(|| SymbolPath::single(&method))
    }

    /// Names the type of a query builder from its construction, through the builder fns that
    /// [`known_apis::BUILDER_FNS`] lists, the methods of [`known_apis::BUILDER_KEEPING_METHODS`]
    /// that return the builder, and the `let` bindings of builders.
    ///
    /// # Returns
    ///
    /// The builder's type name, such as `QueryAs` for `sqlx::query_as::<_, T>(..).bind(x)`, or
    /// [`None`] if `expr` isn't such a builder.
    fn builder_type(&self, expr: &syn::Expr) -> Option<&'static str> {
        match peel_await_and_parens(expr) {
            syn::Expr::MethodCall(method_call)
                if known_apis::BUILDER_KEEPING_METHODS
                    .contains(&method_call.method.to_string().as_str()) =>
            {
                self.builder_type(&method_call.receiver)
            }
            syn::Expr::Call(call) => {
                let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
                    return None;
                };
                let segments = &expr_path.path.segments;
                let is_builder_path = segments.len() == 1
                    || segments.first().is_some_and(|first| first.ident == "sqlx");
                let last = segments.last()?.ident.to_string();
                known_apis::BUILDER_FNS
                    .iter()
                    .find(|(builder_fn, _)| is_builder_path && *builder_fn == last)
                    .map(|(_, builder_type)| *builder_type)
            }
            syn::Expr::Path(expr_path) => expr_path
                .path
                .get_ident()
                .and_then(|ident| self.builder_bindings.get(&ident.to_string()).copied()),
            _ => None,
        }
    }

    /// Names the fn that a call to `path` calls:
    ///
    /// * `Ok`, `Some` and `Err` aren't callees, and neither is a `let` binding of a fn path, as
    ///   [`Self::fn_path_bindings`] describes.
    /// * A `let` closure binding gives the callee of the closure body's tail, if it has one, for a
    ///   call of the closure that isn't unwrapped, as [`Self::classify_let_closure_call`]
    ///   describes. The call is a future that the fn runs if `is_future` is set, so the tail is
    ///   too, as [`ClosureBinding::future_tail_callee`] describes.
    /// * A call of the scanned fn's own name is recursive if the path is unqualified and the
    ///   scanned fn is a free fn. If the path's qualifier is a name of `Self`,
    ///   [`Self::self_call_recursion`] decides.
    /// * A call of a variant or a tuple struct, as [`variant_spellings`] decides, whose value isn't
    ///   a future that the fn runs, returns no `Result`, so a plain value of it leaves nothing. Any
    ///   other path's return is resolved by [`Self::path_return`].
    ///
    /// # Returns
    ///
    /// The callee, or [`None`] if `path` names no fn the scan can name.
    fn path_callee(&self, path: &syn::Path, is_future: bool) -> Option<Callee> {
        let callee_path = self.callee_path(path)?;
        let symbol_path = &callee_path.path;
        if matches!(symbol_path.last(), "Ok" | "Some" | "Err") {
            return None;
        }
        if symbol_path.len() == 1 && self.fn_path_bindings.contains_key(symbol_path.last()) {
            return None;
        }
        if symbol_path.len() == 1
            && let Some(closure_binding) = self.closure_bindings.get(symbol_path.last())
        {
            return if is_future {
                closure_binding.future_tail_callee.clone()
            } else {
                closure_binding.tail_callee.clone()
            };
        }
        let last_segment = path.segments.last()?;
        let declared_return = if !is_future
            && callee_path.form == CallForm::Path
            && variant_spellings(symbol_path).is_some()
        {
            DeclaredReturn::NotResult
        } else {
            self.path_return(path, is_future)
        };
        let recursion = if symbol_path.last() == self.fn_item.name {
            match symbol_path.qualifier() {
                None if !self.fn_item.is_associated => Recursion::Certain,
                Some(qualifier) if self.fn_item.scope.is_self_name(qualifier) => {
                    self.self_call_recursion(Some(qualifier))
                }
                _ => Recursion::No,
            }
        } else {
            Recursion::No
        };
        Some(Callee {
            spellings: CalleeSpellings::new(callee_path),
            position: span::start_position(last_segment.ident.span()),
            recursion,
            passed_scopes: Vec::new(),
            declared_return,
        })
    }

    /// Resolves what the declared return type of the fn that a call to `path` calls tells, as
    /// written, without the normalization of [`Self::symbol`]:
    ///
    /// * A callable parameter that no local binding shadows tells what the outputs of its callable
    ///   bounds tell, as [`Self::callable_param_return`] combines them.
    /// * Any other one-segment path calls the free fns of the file that [`Self::free_fns`] finds,
    ///   none if a local binding shadows the name.
    /// * `Q::name`, where `Q` is `Self`, a name of `Self` or a type name that isn't a generic
    ///   parameter, calls the fns named `name` of the file's inherent impls of `Q`, or of the
    ///   scanned fn's own type if `Q` is a name of `Self`. Trait impl and trait fns are never
    ///   called this way, since an inherent fn of another file may be.
    /// * Any other path is unknown.
    ///
    /// Each fn that may be called is classified by [`FileIndex::declared_return`], as a call whose
    /// value is a future that the fn runs if `is_future` is set, and the fns are combined by
    /// [`combine_declared_returns`].
    ///
    /// # Returns
    ///
    /// What the declared return type tells.
    fn path_return(&self, path: &syn::Path, is_future: bool) -> DeclaredReturn {
        if path.leading_colon.is_some() {
            return DeclaredReturn::Unknown;
        }
        let segments: Vec<&syn::PathSegment> = path.segments.iter().collect();
        match segments.as_slice() {
            [segment] => {
                let name = segment.ident.to_string();
                if self.fn_item.callable_params.contains(&name)
                    && !self.value_origins.contains_key(&name)
                {
                    return self.callable_param_return(&name, is_future);
                }
                let candidates = self.free_fns(&name);
                combine_declared_returns(
                    candidates
                        .iter()
                        .map(|helper_fn| self.file_index.declared_return(helper_fn, is_future)),
                )
            }
            [qualifier, segment] => {
                let qualifier = qualifier.ident.to_string();
                if self.fn_item.scope.is_generic_param(&qualifier) {
                    return DeclaredReturn::Unknown;
                }
                self.inherent_fn_return(&qualifier, &segment.ident.to_string(), false, is_future)
            }
            _ => DeclaredReturn::Unknown,
        }
    }

    /// # Returns
    ///
    /// What the declared return type of `self.method(..)` tells, whose value is a future that the
    /// fn runs if `is_future` is set: that of the methods named `method` with a `self` receiver of
    /// the file's inherent impls of the scanned fn's own type, as [`Self::inherent_fn_return`]
    /// resolves them.
    fn self_method_return(&self, method: &str, is_future: bool) -> DeclaredReturn {
        self.inherent_fn_return("Self", method, true, is_future)
    }

    /// Resolves what the declared return type of the fns named `name` of the file's inherent impls
    /// of `qualifier` tells, or of the scanned fn's own type if `qualifier` is a name of `Self`,
    /// only among the methods with a `self` receiver if `is_method` is set, for a call whose value
    /// is a future that the fn runs if `is_future` is set, as [`FileIndex::declared_return`]
    /// classifies each, combined by [`combine_declared_returns`].
    ///
    /// # Returns
    ///
    /// What the declared return type tells.
    fn inherent_fn_return(
        &self,
        qualifier: &str,
        name: &str,
        is_method: bool,
        is_future: bool,
    ) -> DeclaredReturn {
        let scope = &self.fn_item.scope;
        let is_self_qualifier = scope.is_self_name(qualifier);
        let candidates = self.file_index.helper_fns(name).iter().filter(|helper_fn| {
            let is_owner = helper_fn.owner.is_some_and(|owner| {
                let owner = owner.to_string();
                if is_self_qualifier {
                    scope.is_self_name(&owner)
                } else {
                    owner == qualifier
                }
            });
            helper_fn.kind == HelperKind::Inherent
                && is_owner
                && (!is_method || helper_fn.sig.receiver().is_some())
        });
        combine_declared_returns(
            candidates.map(|helper_fn| self.file_index.declared_return(helper_fn, is_future)),
        )
    }

    /// Combines what the outputs of the callable bounds of the callable parameter `name` tell, as
    /// [`FnItem::callable_param_outputs`] holds them, for a call whose value is a future that the
    /// fn runs if `is_future` is set. Each output is classified by [`declared_return`] with
    /// [`Self::is_opaque_type_name`], except that a `Future` bound, and a `Fn*` bound or a fn
    /// pointer whose future the fn runs, tell nothing.
    ///
    /// # Returns
    ///
    /// What the outputs tell, combined by [`combine_declared_returns`].
    fn callable_param_return(&self, name: &str, is_future: bool) -> DeclaredReturn {
        let Some(outputs) = self.fn_item.callable_param_outputs.get(name) else {
            return DeclaredReturn::Unknown;
        };
        let is_opaque_name = |ident: &syn::Ident| self.is_opaque_type_name(ident);
        combine_declared_returns(outputs.iter().map(|callable_output| match callable_output {
            CallableOutput::Call { output } if !is_future => {
                declared_return(output, &is_opaque_name)
            }
            CallableOutput::AsyncCall { output } => declared_return(output, &is_opaque_name),
            CallableOutput::Call { .. } | CallableOutput::Unknown => DeclaredReturn::Unknown,
        }))
    }

    /// # Returns
    ///
    /// Whether a type named `ident` in the scanned fn may hide a `Result`: a generic type parameter
    /// in scope, an alias of the file, as [`FileIndex::is_alias_name`] decides, or `Self` outside
    /// an impl of a type whose name doesn't end with `Result`, such as in a trait.
    fn is_opaque_type_name(&self, ident: &syn::Ident) -> bool {
        let name = ident.to_string();
        if name == "Self" {
            return self
                .fn_item
                .impl_self_type
                .as_ref()
                .is_none_or(|self_type| self_type.ends_with("Result"));
        }
        self.fn_item.scope.is_generic_param(&name) || self.file_index.is_alias_name(&name)
    }

    /// # Returns
    ///
    /// Whether `closure` declares a return type that isn't a `Result`, as [`declared_return`]
    /// classifies it with [`Self::is_opaque_type_name`], such as `|| -> HookContext { .. }`.
    fn closure_declares_no_result(&self, closure: &syn::ExprClosure) -> bool {
        let syn::ReturnType::Type(..) = &closure.output else {
            return false;
        };
        let is_opaque_name = |ident: &syn::Ident| self.is_opaque_type_name(ident);
        declared_return(&closure.output, &is_opaque_name) == DeclaredReturn::NotResult
    }

    /// Decides how certainly a call of the scanned fn's name through `qualifier`, a name of `Self`,
    /// calls the fn. A [`None`] qualifier is a call through `self.`, as in `self.name(..)`.
    ///
    /// In a trait impl, a call through `Self`, the self type or `self.` calls the type's inherent
    /// fn of the name if there is one:
    ///
    /// * If an inherent impl of the file has it, the call isn't recursive.
    /// * Otherwise another file may have it, so the call is possibly recursive.
    ///
    /// Any other call, such as one through the trait's name or one outside a trait impl, is
    /// recursive.
    ///
    /// # Returns
    ///
    /// The call's recursion.
    fn self_call_recursion(&self, qualifier: Option<&str>) -> Recursion {
        let Some(self_type) = self
            .fn_item
            .trait_impl_self_type
            .as_deref()
            .filter(|self_type| {
                qualifier.is_none_or(|qualifier| qualifier == "Self" || qualifier == *self_type)
            })
        else {
            return Recursion::Certain;
        };
        if self
            .file_index
            .has_inherent_fn(self_type, &self.fn_item.name)
        {
            Recursion::No
        } else {
            Recursion::Possible
        }
    }

    /// Classifies an error expression, after peeling parentheses, `.await`, `.into()`,
    /// `Into::into(x)`, `X::from(x)` and `Box::new(x)`:
    ///
    /// * A path whose last segment is upper camel case is that unit variant.
    /// * A call to a path is classified by [`Self::classify_constructor`].
    /// * A struct literal is its path.
    /// * `anyhow!(..)` and `format_err!(..)` are `anyhow::Error`.
    /// * A literal or a message built in place, as [`is_literal_or_message`] decides, has no error
    ///   to document.
    /// * Blocks, `if` and `match` are the union of their tail expressions.
    /// * `x.clone()` is classified through `x` if all of `x`'s branches are errors, and is unknown
    ///   otherwise.
    /// * A method of `self`, such as `self.classify(error)`, is resolved as a helper `Self::name`
    ///   if `mode` is [`HelperMode::Mapper`], and is unknown otherwise.
    /// * Any other method call, or a call to something other than a path, is unknown.
    /// * Anything else, such as a variable, is a value.
    ///
    /// # Returns
    ///
    /// The errors `expr` can evaluate to.
    fn classify_error(&self, expr: &syn::Expr, mode: HelperMode) -> ErrorSet {
        if is_literal_or_message(expr) {
            return ErrorSet::literal();
        }
        match peel_conversions(expr) {
            syn::Expr::Path(expr_path) => match self.symbol(&expr_path.path) {
                Some(path) if path.last() == "None" => ErrorSet::default(),
                Some(path) if is_upper_camel_case(path.last()) => {
                    let error_type = path.parent();
                    ErrorSet::single(Spellings::of_error(path, error_type))
                }
                Some(path) if path.len() == 1 => self
                    .error_bindings
                    .get(path.last())
                    .cloned()
                    .unwrap_or_else(|| {
                        if self.helper_error_bindings.contains_key(path.last()) {
                            ErrorSet::unknown()
                        } else {
                            ErrorSet::value()
                        }
                    }),
                _ => ErrorSet::value(),
            },
            syn::Expr::Call(call) => match peel_parens(&call.func) {
                syn::Expr::Path(expr_path) => self
                    .symbol(&expr_path.path)
                    .map_or_else(ErrorSet::unknown, |path| {
                        self.classify_constructor(&path, mode)
                    }),
                _ => ErrorSet::unknown(),
            },
            syn::Expr::MethodCall(method_call)
                if mode == HelperMode::Mapper
                    && is_ident_path(peel_parens(&method_call.receiver), "self") =>
            {
                SymbolPath::parse(&format!("Self::{}", method_call.method))
                    .map_or_else(ErrorSet::unknown, |path| self.resolve_helper(&path, mode))
            }
            syn::Expr::MethodCall(method_call)
                if method_call.method == "clone" && method_call.args.is_empty() =>
            {
                let error_set = self.classify_error(&method_call.receiver, mode);
                if error_set.has_unknown || error_set.has_value || error_set.errors.is_empty() {
                    ErrorSet::unknown()
                } else {
                    error_set
                }
            }
            syn::Expr::MethodCall(_) => ErrorSet::unknown(),
            syn::Expr::Struct(expr_struct) => self
                .struct_literal_spellings(expr_struct)
                .map_or_else(ErrorSet::unknown, ErrorSet::single),
            syn::Expr::Macro(expr_macro) if is_anyhow_constructor(&expr_macro.mac) => {
                ErrorSet::single(anyhow_error_spellings())
            }
            syn::Expr::Block(expr_block) => self.classify_block_error(&expr_block.block, mode),
            syn::Expr::Unsafe(expr_unsafe) => self.classify_block_error(&expr_unsafe.block, mode),
            syn::Expr::If(expr_if) => {
                let mut error_set = self.classify_block_error(&expr_if.then_branch, mode);
                if let Some((_, else_branch)) = &expr_if.else_branch {
                    error_set.union(self.classify_error(else_branch, mode));
                }
                error_set
            }
            syn::Expr::Match(expr_match) => {
                let mut error_set = ErrorSet::default();
                for arm in &expr_match.arms {
                    error_set.union(self.classify_error(&arm.body, mode));
                }
                error_set
            }
            _ => ErrorSet::value(),
        }
    }

    /// # Returns
    ///
    /// The errors of `block`'s tail expression, or nothing if it has none.
    fn classify_block_error(&self, block: &syn::Block, mode: HelperMode) -> ErrorSet {
        blocks::tail(block).map_or_else(ErrorSet::default, |tail| self.classify_error(tail, mode))
    }

    /// # Returns
    ///
    /// The errors that the values of `leaves` evaluate to, as [`Self::classify_error`] finds them
    /// with `mode`, leaving out the values that never produce one, as [`is_diverging`] decides.
    fn outcome_errors(&self, leaves: Vec<OutcomeLeaf<'_>>, mode: HelperMode) -> ErrorSet {
        let mut error_set = ErrorSet::default();
        for leaf in leaves {
            if !is_diverging(leaf.expr) {
                error_set.union(self.classify_error(leaf.expr, mode));
            }
        }
        error_set
    }

    /// Classifies a call to `path`, an error constructor or a helper:
    ///
    /// * A constructor, as [`Self::constructor_spellings`] decides, is the error it spells,
    ///   whatever its arguments are.
    /// * `Ok`, `Some` and `Err` are no error.
    /// * Anything else is a helper, resolved as [`Self::resolve_helper`] does with `mode`.
    ///
    /// # Returns
    ///
    /// The errors the call can evaluate to.
    fn classify_constructor(&self, path: &SymbolPath, mode: HelperMode) -> ErrorSet {
        if let Some(spellings) = self.constructor_spellings(path) {
            return ErrorSet::single(spellings);
        }
        if is_transparent_wrapper(path) {
            return ErrorSet::default();
        }
        self.resolve_helper(path, mode)
    }

    /// Spells a call to `path` if it calls a constructor:
    ///
    /// * A variant or a tuple struct, as [`variant_spellings`] decides, is that value.
    /// * `T::ctor` with an upper camel case `T` other than a name of `Self` is the type `T`, with
    ///   `T::Ctor` in upper camel case and `T::ctor` itself as alternative spellings.
    ///
    /// # Returns
    ///
    /// The spellings of the value the call builds, or [`None`] if `path` is no constructor.
    fn constructor_spellings(&self, path: &SymbolPath) -> Option<Spellings> {
        if is_upper_camel_case(path.last()) {
            return variant_spellings(path);
        }
        if !self.is_type_constructor_path(path) {
            return None;
        }
        let qualifier = path.qualifier()?;
        let type_path = path.parent()?;
        let mut spellings = Spellings::of_error(type_path.clone(), Some(type_path));
        if let Some(variant_path) =
            SymbolPath::parse(&format!("{qualifier}::{}", upper_camel_case(path.last())))
        {
            spellings.push(variant_path);
        }
        spellings.push(path.clone());
        Some(spellings)
    }

    /// # Returns
    ///
    /// The spellings of the value that `expr_struct` builds, or [`None`] if nothing is left of its
    /// path.
    fn struct_literal_spellings(&self, expr_struct: &syn::ExprStruct) -> Option<Spellings> {
        let path = self.symbol(&expr_struct.path)?;
        let error_type = path.parent();
        Some(Spellings::of_error(path, error_type))
    }

    /// # Returns
    ///
    /// The path of `call` and the spellings of the value it builds, if it calls a constructor, as
    /// [`Self::constructor_spellings`] decides, and isn't a conversion that [`conversion_operand`]
    /// peels, such as `Box::new(x)`.
    ///
    /// # Type Parameters
    ///
    /// * `'call` - The lifetime of the call.
    fn constructor_call<'call>(
        &self,
        call: &'call syn::ExprCall,
    ) -> Option<(&'call syn::Path, Spellings)> {
        if conversion_call_operand(call).is_some() {
            return None;
        }
        let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
            return None;
        };
        let spellings = self.constructor_spellings(&self.symbol(&expr_path.path)?)?;
        Some((&expr_path.path, spellings))
    }

    /// Records the position of each path that `expr` holds as data of `constructors`, the
    /// constructors whose arguments or fields `expr` is in, outermost first, in
    /// [`Self::data_constructors`]. Only the positions whose value is `expr`'s value are followed,
    /// as [`Self::classify_error`] reads them:
    ///
    /// * A path is data.
    /// * A constructor call or a struct literal is data, and its arguments or fields are data of it
    ///   too.
    /// * Conversions, references, `Ok`, `Some` and `Err`, an argument-less `.clone()`, and the
    ///   tails of blocks, `if` branches and `match` arms are followed to their value.
    /// * Anything else holds no data, such as a helper or a method call, a macro, a closure, an
    ///   async block, `?`, `return`, an operator, or a block's statements: the value of a path
    ///   written there may still be an error.
    fn record_constructor_data(&mut self, expr: &syn::Expr, constructors: &mut Vec<SymbolPath>) {
        match peel_conversions(expr) {
            syn::Expr::Reference(expr_reference) => {
                self.record_constructor_data(&expr_reference.expr, constructors);
            }
            syn::Expr::Path(expr_path) => {
                self.data_constructors
                    .entry(path_position(&expr_path.path))
                    .or_insert_with(|| constructors.clone());
            }
            syn::Expr::Call(call) => {
                if let Some((path, spellings)) = self.constructor_call(call) {
                    self.data_constructors
                        .entry(path_position(path))
                        .or_insert_with(|| constructors.clone());
                    self.record_constructor_args(spellings.primary(), &call.args, constructors);
                } else if let syn::Expr::Path(expr_path) = peel_parens(&call.func)
                    && self
                        .symbol(&expr_path.path)
                        .is_some_and(|path| is_transparent_wrapper(&path))
                {
                    for arg in &call.args {
                        self.record_constructor_data(arg, constructors);
                    }
                }
            }
            syn::Expr::Struct(expr_struct) => {
                if let Some(spellings) = self.struct_literal_spellings(expr_struct) {
                    self.data_constructors
                        .entry(path_position(&expr_struct.path))
                        .or_insert_with(|| constructors.clone());
                    self.record_constructor_args(
                        spellings.primary(),
                        struct_literal_values(expr_struct),
                        constructors,
                    );
                }
            }
            syn::Expr::MethodCall(method_call)
                if method_call.method == "clone" && method_call.args.is_empty() =>
            {
                self.record_constructor_data(&method_call.receiver, constructors);
            }
            syn::Expr::Block(expr_block) => {
                self.record_block_constructor_data(&expr_block.block, constructors);
            }
            syn::Expr::Unsafe(expr_unsafe) => {
                self.record_block_constructor_data(&expr_unsafe.block, constructors);
            }
            syn::Expr::If(expr_if) => {
                self.record_block_constructor_data(&expr_if.then_branch, constructors);
                if let Some((_, else_branch)) = &expr_if.else_branch {
                    self.record_constructor_data(else_branch, constructors);
                }
            }
            syn::Expr::Match(expr_match) => {
                for arm in &expr_match.arms {
                    self.record_constructor_data(&arm.body, constructors);
                }
            }
            _ => {}
        }
    }

    /// Records the paths that `block`'s tail expression holds as data of `constructors`, as
    /// [`Self::record_constructor_data`] does.
    fn record_block_constructor_data(
        &mut self,
        block: &syn::Block,
        constructors: &mut Vec<SymbolPath>,
    ) {
        if let Some(tail) = blocks::tail(block) {
            self.record_constructor_data(tail, constructors);
        }
    }

    /// Records the paths that `values`, the arguments or fields of the constructor spelled
    /// `primary`, hold as its data and as data of `constructors`, the constructors around it,
    /// outermost first, as [`Self::record_constructor_data`] does.
    ///
    /// # Type Parameters
    ///
    /// * `'expr` - The lifetime of the values.
    fn record_constructor_args<'expr>(
        &mut self,
        primary: &SymbolPath,
        values: impl IntoIterator<Item = &'expr syn::Expr>,
        constructors: &mut Vec<SymbolPath>,
    ) {
        constructors.push(primary.clone());
        for value in values {
            self.record_constructor_data(value, constructors);
        }
        constructors.pop();
    }

    /// Records `path`, written at `position`, as a data mention if [`Self::data_constructors`]
    /// holds the position, and as a mention otherwise.
    fn record_path_mention(&mut self, path: SymbolPath, position: Position) {
        match self.data_constructors.get(&position) {
            Some(constructors) => {
                let data_mention = DataMention {
                    path,
                    constructors: constructors.clone(),
                };
                self.data_mentions.entry(position).or_insert(data_mention);
            }
            None => {
                self.facts.mentions.insert(path);
            }
        }
    }

    /// # Returns
    ///
    /// Whether `path` names a constructor fn of a type: its last segment isn't upper camel case,
    /// and its qualifier is, and isn't a name of the fn's `Self` type, such as `DecodeError::new`.
    fn is_type_constructor_path(&self, path: &SymbolPath) -> bool {
        !is_upper_camel_case(path.last())
            && path.qualifier().is_some_and(|qualifier| {
                is_upper_camel_case(qualifier) && !self.fn_item.scope.is_self_name(qualifier)
            })
    }

    /// Resolves a helper one level deep, by `mode`:
    ///
    /// * [`HelperMode::Off`] resolves nothing.
    /// * [`HelperMode::Builder`] resolves a `let` closure binding named `path` whose
    ///   [`ClosureBinding::error_set`] is built, an error factory, to those errors. Any other `let`
    ///   closure binding is unknown. Otherwise, it resolves an error-building helper, as
    ///   [`Self::builder_helper`] qualifies it.
    /// * [`HelperMode::Mapper`] resolves a `let` closure binding named `path` to its
    ///   [`ClosureBinding::mapper_error_set`], or else the same-file fns that [`Self::helper_fns`]
    ///   finds to the errors of their tail and `return` expressions, as [`Self::outcome_errors`]
    ///   finds them. A parameter passed on is a value, and a nested helper call is unknown.
    ///
    /// # Returns
    ///
    /// The errors, or an unknown set if no helper is resolved.
    fn resolve_helper(&self, path: &SymbolPath, mode: HelperMode) -> ErrorSet {
        match mode {
            HelperMode::Off => ErrorSet::unknown(),
            HelperMode::Builder => {
                if path.len() == 1
                    && let Some(closure_binding) = self.closure_bindings.get(path.last())
                {
                    return if closure_binding.error_set.is_built() {
                        closure_binding.error_set.clone()
                    } else {
                        ErrorSet::unknown()
                    };
                }
                self.builder_helper(path)
                    .map_or_else(ErrorSet::unknown, |errors| ErrorSet {
                        errors,
                        ..ErrorSet::default()
                    })
            }
            HelperMode::Mapper => {
                if path.len() == 1
                    && let Some(closure_binding) = self.closure_bindings.get(path.last())
                {
                    return closure_binding.mapper_error_set.clone();
                }
                let helper_fns = self.helper_fns(path);
                if helper_fns.is_empty() {
                    return ErrorSet::unknown();
                }
                let mut error_set = ErrorSet::default();
                for helper_fn in helper_fns {
                    error_set
                        .union(self.outcome_errors(helper_fn.outcome_leaves(), HelperMode::Off));
                }
                error_set
            }
        }
    }

    /// Finds the same-file fns that a call to `path` may call:
    ///
    /// * An unqualified path calls the free fns that [`Self::free_fns`] finds.
    /// * A path qualified by a name of `Self` calls a fn of the scanned fn's impl or trait.
    /// * A path qualified by another name calls a fn of an impl of that type, or of that trait.
    /// * When no fn fits a qualified path, every fn named after its last segment is a candidate.
    ///
    /// # Returns
    ///
    /// The candidate fns.
    fn helper_fns(&self, path: &SymbolPath) -> Vec<HelperFn<'ast>> {
        let Some(qualifier) = path.qualifier() else {
            return self.free_fns(path.last());
        };
        let helper_fns = self.file_index.helper_fns(path.last());
        let scope = &self.fn_item.scope;
        let fits = |helper_fn: &&HelperFn<'ast>| {
            let owner = helper_fn.owner.map(ToString::to_string);
            if scope.is_self_name(qualifier) {
                owner.is_some_and(|owner| scope.is_self_name(&owner))
            } else {
                owner.as_deref() == Some(qualifier)
            }
        };
        let fitting: Vec<HelperFn<'ast>> = helper_fns.iter().filter(fits).copied().collect();
        if fitting.is_empty() {
            helper_fns.to_vec()
        } else {
            fitting
        }
    }

    /// # Returns
    ///
    /// The free fns of the file that an unqualified call to `name` may call, as
    /// [`FileIndex::free_fns_in_scope`] finds them for the scanned fn's module, or none if a local
    /// binding shadows `name`, as [`Self::is_local_binding`] decides.
    fn free_fns(&self, name: &str) -> Vec<HelperFn<'ast>> {
        if self.is_local_binding(name) {
            return Vec::new();
        }
        self.file_index
            .free_fns_in_scope(name, &self.fn_item.module_path)
    }

    /// # Returns
    ///
    /// Whether `name` is bound by a parameter of the fn or by a local binding in effect, such as a
    /// `let`, a `for` pattern, a `match` arm's pattern or a closure's parameter.
    fn is_local_binding(&self, name: &str) -> bool {
        self.fn_item.param_names.iter().any(|param| param == name)
            || self
                .fn_item
                .pattern_param_names
                .iter()
                .any(|param| param == name)
            || self.value_origins.contains_key(name)
            || self.closure_bindings.contains_key(name)
    }

    /// Finds the one same-file fn that a call to the helper `path` calls, if it qualifies by its
    /// location as a pass-through or error-building helper: a free fn called by an unqualified path
    /// that [`Self::free_fns`] finds, or an inherent fn of the scanned fn's own type called as
    /// `Self::name`. A trait method, a trait impl method and a method called as `self.name(..)`
    /// don't qualify.
    ///
    /// # Returns
    ///
    /// The fn, or [`None`] if no fn or several fns qualify.
    fn qualified_helper(&self, path: &SymbolPath) -> Option<HelperFn<'ast>> {
        let scope = &self.fn_item.scope;
        let name = path.last();
        let candidates = match path.qualifier() {
            None => self.free_fns(name),
            Some(qualifier) if scope.is_self_name(qualifier) => self
                .file_index
                .helper_fns(name)
                .iter()
                .filter(|helper_fn| {
                    helper_fn.kind == HelperKind::Inherent
                        && helper_fn
                            .owner
                            .is_some_and(|owner| scope.is_self_name(&owner.to_string()))
                })
                .copied()
                .collect(),
            Some(_) => Vec::new(),
        };
        match candidates.as_slice() {
            [helper_fn] => Some(*helper_fn),
            _ => None,
        }
    }

    /// Qualifies `path` as a pass-through helper, which hands back the error it is given or builds
    /// one: [`Self::qualified_helper`] finds it, [`pass_through::error_param`] finds its error
    /// parameter, and each of its tail and `return` values is the error parameter unchanged, as
    /// [`PassThrough::passed_param`] decides, or an error it builds, with at least one of the
    /// former.
    ///
    /// # Returns
    ///
    /// The helper's error parameter and built errors, or [`None`] if it doesn't qualify.
    fn pass_through_helper(&self, path: &SymbolPath) -> Option<PassThroughHelper> {
        let helper_fn = self.qualified_helper(path)?;
        let param_index = pass_through::error_param(helper_fn.sig)?;
        let pass_through = PassThrough::new(helper_fn.sig, helper_fn.block);
        let mut built = ErrorSet::default();
        let mut passes_param = false;
        for leaf in helper_fn.outcome_leaves() {
            if pass_through.passed_param(&leaf) == Some(param_index) {
                passes_param = true;
                continue;
            }
            let error_set = self.classify_error(leaf.expr, HelperMode::Off);
            if !error_set.is_built() {
                return None;
            }
            built.union(error_set);
        }
        passes_param.then_some(PassThroughHelper {
            param_index,
            takes_only_error: helper_fn.sig.inputs.len() == 1,
            built: built.errors,
        })
    }

    /// Qualifies `path` as an error-building helper: [`Self::qualified_helper`] finds it,
    /// [`pass_through::plain_error_type`] holds for its signature, and each of its tail and
    /// `return` values is an error it builds.
    ///
    /// # Returns
    ///
    /// The errors the helper builds, or [`None`] if it doesn't qualify.
    fn builder_helper(&self, path: &SymbolPath) -> Option<Vec<Spellings>> {
        let helper_fn = self.qualified_helper(path)?;
        pass_through::plain_error_type(helper_fn.sig)?;
        let mut built = ErrorSet::default();
        for leaf in helper_fn.outcome_leaves() {
            let error_set = self.classify_error(leaf.expr, HelperMode::Off);
            if !error_set.is_built() {
                return None;
            }
            built.union(error_set);
        }
        (!built.errors.is_empty()).then_some(built.errors)
    }

    /// Classifies the argument of `.map_err(..)`, with `mode` [`HelperMode::Mapper`], or of
    /// `.ok_or_else(..)`, with `mode` [`HelperMode::Builder`]:
    ///
    /// * A conversion fn, such as `Into::into`, and a closure whose one value is its parameter,
    ///   converted or not, convert or pass the error on.
    /// * In [`HelperMode::Mapper`], a pass-through helper, as [`Self::pass_through_helper`]
    ///   qualifies it, passed by name with no other parameter, or called by a closure with the
    ///   closure's parameter as its error parameter, such as `|e| classify(e, &row)`, passes the
    ///   error on or builds its errors.
    /// * A closure's parameter is the error only as [`closure_error_parameter`] decides.
    /// * A fn path qualified by a module, such as `other::helper`, is a mapper the scan can't
    ///   resolve.
    /// * Any other path builds the errors that [`Self::classify_error`] finds with `mode`, and so
    ///   does a closure, with the errors of its values that [`Self::outcome_errors`] finds. In
    ///   [`HelperMode::Mapper`], a closure's values are its tail and its `return` values, and a
    ///   mapper with more than one target maps in [`Mapper::Several`] ways, as
    ///   [`ErrorSet::into_mapper`] decides. In [`HelperMode::Builder`], a closure's values are
    ///   those of its tail.
    ///
    /// # Returns
    ///
    /// How the argument transforms an error.
    fn classify_mapper(&self, mapper: &syn::Expr, mode: HelperMode) -> Mapper {
        match peel_parens(mapper) {
            syn::Expr::Path(expr_path) => {
                let Some(path) = self.symbol(&expr_path.path) else {
                    return Mapper::Unknown {
                        description: "an unknown mapper".to_owned(),
                    };
                };
                if let Some(Mapping::Converted { target }) = self.conversion_fn_target(&path) {
                    return Mapper::Conversion { target };
                }
                if mode == HelperMode::Mapper
                    && let Some(helper) = self.pass_through_helper(&path)
                    && helper.takes_only_error
                {
                    return Mapper::PassThrough {
                        built: helper.built,
                    };
                }
                let description = format!("`{path}`");
                if path
                    .qualifier()
                    .is_some_and(|qualifier| !is_upper_camel_case(qualifier))
                    && !is_upper_camel_case(path.last())
                {
                    return Mapper::Unknown { description };
                }
                self.classify_constructor(&path, mode)
                    .into_mapper(mode)
                    .unwrap_or(Mapper::Unknown { description })
            }
            syn::Expr::Closure(closure) => {
                let leaves = match mode {
                    HelperMode::Mapper => closure_outcome_leaves(closure),
                    HelperMode::Off | HelperMode::Builder => {
                        pass_through::outcome_leaves(peel_block_tail(&closure.body))
                    }
                };
                let leaves: Vec<OutcomeLeaf<'_>> = leaves
                    .into_iter()
                    .filter(|leaf| !is_diverging(leaf.expr))
                    .collect();
                if let [leaf] = leaves.as_slice()
                    && let Some(parameter) = closure_error_parameter(closure)
                    && !leaf.is_rebound(&parameter)
                {
                    if is_conversion_of(leaf.expr, &parameter) {
                        return match self.explicit_conversion(leaf.expr) {
                            Some(Mapping::Converted { target }) => Mapper::Conversion { target },
                            _ => Mapper::Identity,
                        };
                    }
                    if mode == HelperMode::Mapper
                        && let Some(helper) = self.passing_helper_call(leaf.expr, &parameter)
                    {
                        return Mapper::PassThrough {
                            built: helper.built,
                        };
                    }
                }
                self.outcome_errors(leaves, mode)
                    .into_mapper(mode)
                    .unwrap_or_else(|| Mapper::Unknown {
                        description: "a closure".to_owned(),
                    })
            }
            _ => Mapper::Unknown {
                description: "an expression".to_owned(),
            },
        }
    }

    /// # Returns
    ///
    /// The pass-through helper that `expr` calls with the plain name `error` as its error
    /// parameter, such as `classify(error, &row)`, as [`Self::pass_through_helper`] qualifies it,
    /// or [`None`] if `expr` is no such call.
    fn passing_helper_call(&self, expr: &syn::Expr, error: &str) -> Option<PassThroughHelper> {
        let syn::Expr::Call(call) = peel_parens(expr) else {
            return None;
        };
        let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
            return None;
        };
        let helper = self.pass_through_helper(&self.symbol(&expr_path.path)?)?;
        call.args
            .iter()
            .nth(helper.param_index)
            .is_some_and(|arg| is_ident_path(peel_parens(arg), error))
            .then_some(helper)
    }

    /// Records the errors of an `Err(..)` call that leaves the fn at `site`, unless it passes on a
    /// binding whose forwarding is already recorded:
    ///
    /// * The binding of an `Err(binding)` pattern of a call forwards the call, also under a
    ///   conversion or `.clone()`, such as the `e` of `Err(e)` in an arm of a `match` on `load()`
    ///   or of `let Err(e) = load() else { .. };`. A conversion of it maps the call's error as
    ///   [`Self::passed_binding_mapping`] finds, and the binding passed on unchanged keeps the
    ///   mapping of the call's error adaptor, as in `let Err(e) = load().map_err(Error::Io)`. An
    ///   anyhow context of it, such as `Err(e.context(..))`, wraps the call's error in an anyhow
    ///   context, and any other method of it, such as `Err(e.in_archive(..))`, maps it into
    ///   something unknown, an `EitherUnknown`.
    /// * A variant or struct built from such a binding, such as `Err(Error::Load(e))`, maps the
    ///   call's error into the errors it builds, if they are known, as
    ///   [`Self::mapped_err_obligation`] describes.
    /// * A helper given such a binding is classified by [`Self::record_err_helper_call`].
    /// * An error that a callable whose body the scan can't read builds, as
    ///   [`Self::unread_builder`] finds it, such as `Err(not_found())` of a callable parameter, is
    ///   recorded by [`Self::record_returned_from`].
    /// * The errors its argument classifies to are returned directly. They are converted into the
    ///   fn's own error type when the argument is converted, or is a call of an error factory whose
    ///   value is converted, as [`Self::factory_conversion`] finds it, or when `site` is a `?`.
    /// * The errors that an error-building helper call such as `Err(invalid(path))` builds, as
    ///   [`Self::builder_helper`] qualifies it, or that a call of an error factory such as
    ///   `Err(too_large())` builds, as [`Self::resolve_helper`] resolves it, are returned directly
    ///   too. The helper returns an error rather than a `Result`, so it can't fail and is never a
    ///   callee to forward.
    /// * An operator expression, or a name bound to one, such as `Err(a + b)` or `Err(total)` after
    ///   `let total = a + b;`, is returned directly as the fn's own error type when the `Err(..)`
    ///   is returned from the fn itself, not at a `?` or in a scope being unwrapped, as
    ///   [`Self::builds_own_error`] decides.
    /// * Any other value, such as `Err(error)` or `Err(error.into())`, is an opaque site.
    /// * An unknown helper is an opaque site too, unless the helper call's errors are all unknown.
    ///   That call is a `HelperError` instead, of the type that [`Self::helper_error_type`] finds.
    fn record_err_call(&mut self, call: &syn::ExprCall, site: Site) {
        let Some(position) = err_position(call) else {
            return;
        };
        if self.forwarded_sites.contains(&position) {
            return;
        }
        let Some(arg) = call.args.first() else {
            self.record_opaque(position, site, true, "`Err()` returns no error".to_owned());
            return;
        };
        if let Some(err_binding) = self.err_binding_of(arg) {
            let call_binding = err_binding.call_binding;
            match self.passed_binding_mapping(arg) {
                Mapping::Unchanged => self.record_bound_forward(call_binding, site),
                mapping => self.record_forward(call_binding.callee, site, mapping),
            }
            return;
        }
        if let syn::Expr::MethodCall(method_call) = peel_conversions(arg)
            && let Some(callee) = self.err_binding_callee_of(&method_call.receiver)
        {
            if is_context_call(method_call) {
                self.record_context_forward(callee, site);
            } else {
                let mapper = format!("`.{}(..)`", method_call.method);
                self.record_either_unknown(callee, mapper, site);
            }
            return;
        }
        if let Some(callee) = self.wrapped_err_binding_callee(arg)
            && let Some(kind) = self.mapped_err_obligation(
                callee.spellings,
                self.classify_error(arg, HelperMode::Mapper),
                is_conversion(arg) || site.is_try(),
            )
        {
            let call_position = site.position_or(callee.position);
            self.record_call(kind, call_position, &callee.passed_scopes, site, false);
            return;
        }
        if self.record_err_helper_call(arg, position, site) {
            return;
        }
        if let Some(builder) = self.unread_builder(arg) {
            self.record_returned_from(builder, arg, position, site);
            return;
        }
        if self.builds_own_error(arg, site)
            && let Some(own_error_type) = &self.fn_item.own_error_type
        {
            let error = Spellings::of_error(own_error_type.clone(), Some(own_error_type.clone()));
            let kind = ObligationKind::Direct {
                error,
                mapping: Mapping::Unchanged,
            };
            self.record(kind, position, false);
            self.forwarded_sites.insert(position);
            self.opaque_sites.remove(&position);
            return;
        }
        let error_set = self.classify_error(arg, HelperMode::Builder);
        let factory_conversion = self.factory_conversion(arg);
        let converts = is_conversion(arg) || factory_conversion.is_some() || site.is_try();
        let explicit = self
            .explicit_conversion(arg)
            .or(factory_conversion)
            .unwrap_or(Mapping::Unchanged);
        let is_converted_value = error_set.errors.is_empty()
            && !error_set.has_unknown
            && error_set.has_value
            && is_conversion(arg);
        let is_unattributed = if is_converted_value {
            true
        } else {
            let is_attributed = self.record_helper_error(arg, &error_set, converts, position);
            self.record_error_set(error_set, position, converts, &explicit) && !is_attributed
        };
        if is_unattributed {
            let shown = expr_text::render(arg)
                .map_or_else(|| "`Err(..)`".to_owned(), |text| format!("`Err({text})`"));
            let description = format!("{shown} returns {}", self.site_origin(arg));
            self.record_opaque(position, site, true, description);
        }
    }

    /// # Returns
    ///
    /// Whether the argument `arg` of an `Err(..)` whose value leaves the fn at `site` builds the
    /// fn's own error in place: `arg` is an operator expression, as [`is_operator_expr`] decides,
    /// or a name bound to one, as [`Self::operator_bindings`] holds them, and the `Err(..)` is in a
    /// return position of the fn itself, not at a `?` or in a scope being unwrapped, so that no
    /// conversion follows and the compiler fixes the value's type to the fn's error type.
    fn builds_own_error(&self, arg: &syn::Expr, site: Site) -> bool {
        let is_operator = is_operator_expr(arg)
            || matches!(
                peel_parens(arg),
                syn::Expr::Path(expr_path) if expr_path.path.get_ident().is_some_and(
                    |ident| self.operator_bindings.contains(&ident.to_string())
                )
            );
        is_operator && self.is_own_return_site(site)
    }

    /// # Returns
    ///
    /// Whether an error that leaves at `site` is returned from the fn itself: `site` isn't a `?`,
    /// and the error is in no nested scope and in no scope being unwrapped, so that the compiler
    /// fixes the error's type to the fn's error type unless it is converted.
    fn is_own_return_site(&self, site: Site) -> bool {
        !site.is_try()
            && self.nested_scopes.is_empty()
            && self.unwrapping.is_empty()
            && self.exit_adaptor == BoundAdaptor::None
    }

    /// Records the error that `built`, a call of `builder` whose body the scan can't read, or a
    /// name bound to one, builds, as a `ReturnedFrom` at `position`, where it leaves the fn at
    /// `site`. The error is converted when `built` is converted or `site` is a `?`, and an explicit
    /// conversion of it, as [`Self::explicit_conversion`] finds it, maps it unless the error is of
    /// the conversion's target type already. Its type is:
    ///
    /// * The fn's own error type where an unconverted error is returned from the fn itself, as
    ///   [`Self::is_own_return_site`] decides.
    /// * Otherwise, or if the fn's own error type is unknown, the declared output type of a
    ///   callable parameter, as [`Self::callable_param_error_type`] finds it.
    /// * Unknown otherwise.
    fn record_returned_from(
        &mut self,
        builder: CalleePath,
        built: &syn::Expr,
        position: Position,
        site: Site,
    ) {
        let converts = is_conversion(built) || site.is_try();
        let own_error_type = self
            .fn_item
            .own_error_type
            .clone()
            .filter(|_| !converts && self.is_own_return_site(site));
        let error_type = own_error_type.or_else(|| match builder.form {
            CallForm::Local => self.callable_param_error_type(builder.path.last()),
            CallForm::Path
            | CallForm::Generic
            | CallForm::Method
            | CallForm::SelfMethod
            | CallForm::OwnMethod => None,
        });
        let mapping = match self.explicit_conversion(built) {
            Some(Mapping::Converted {
                target: Some(target),
            }) if error_type.as_ref().is_some_and(|error_type| {
                self.file_index
                    .names_same_type(&self.fn_item.scope, error_type, &target)
            }) =>
            {
                Mapping::Unchanged
            }
            Some(mapping) => mapping,
            None => Mapping::Unchanged,
        };
        let kind = ObligationKind::ReturnedFrom {
            builder,
            error_type,
            mapping,
        };
        self.record(kind, position, false);
    }

    /// Finds the callable whose body the scan can't read that builds the error `built`, after
    /// peeling conversions, `.await`, parentheses and `.clone()`: the callee of a call to a path,
    /// as [`Self::unread_builder_path`] finds it, or the builder of a name that
    /// [`Self::unread_builder_bindings`] binds. A method call has none.
    ///
    /// # Returns
    ///
    /// The builder, or [`None`] if `built` isn't built by such a callable.
    fn unread_builder(&self, built: &syn::Expr) -> Option<CalleePath> {
        match peel_clones(built) {
            syn::Expr::Call(call) => match peel_parens(&call.func) {
                syn::Expr::Path(expr_path) => self.unread_builder_path(&expr_path.path),
                _ => None,
            },
            syn::Expr::Path(expr_path) => {
                let ident = expr_path.path.get_ident()?;
                self.unread_builder_bindings
                    .get(&ident.to_string())
                    .cloned()
            }
            _ => None,
        }
    }

    /// Finds the callable that a call to `path` calls, if the scan can't read its body:
    ///
    /// * A callable parameter of the fn that no local binding shadows, as
    ///   [`Self::callable_param_callee`] finds it, is a `Local`.
    /// * A fn path, as [`Self::callee_path`] spells it with the form [`CallForm::Path`], whose last
    ///   segment isn't in upper camel case and that the file doesn't declare, as
    ///   [`Self::is_declared_in_file`] decides, such as `errors::not_found` or
    ///   `ExecutorError::incompatible_version` of another file. A local binding, such as a `let`
    ///   closure, has the form [`CallForm::Local`].
    ///
    /// # Returns
    ///
    /// The callable, or [`None`] if `path` calls none.
    fn unread_builder_path(&self, path: &syn::Path) -> Option<CalleePath> {
        if let Some(callee) = self.callable_param_callee(path) {
            return Some(callee.spellings.primary().clone());
        }
        let callee_path = self.callee_path(path)?;
        let symbol_path = &callee_path.path;
        let is_unread = callee_path.form == CallForm::Path
            && !is_upper_camel_case(symbol_path.last())
            && !self.is_declared_in_file(symbol_path);
        is_unread.then_some(callee_path)
    }

    /// Decides whether the file declares the fn that a call to `path` calls, by its spelling:
    ///
    /// * A one-segment path calls a free fn of the file, as [`Self::free_fns`] finds it.
    /// * A path qualified by a name of `Self` calls a fn of an impl or a trait of the fn's own
    ///   type.
    /// * A path qualified by another name in upper camel case calls a fn of an impl of that type,
    ///   or of that trait.
    /// * A path qualified by a module calls a free fn of that name anywhere in the file.
    ///
    /// # Returns
    ///
    /// Whether the file declares such a fn.
    fn is_declared_in_file(&self, path: &SymbolPath) -> bool {
        let name = path.last();
        let Some(qualifier) = path.qualifier() else {
            return !self.free_fns(name).is_empty();
        };
        let scope = &self.fn_item.scope;
        self.file_index
            .helper_fns(name)
            .iter()
            .any(|helper_fn| match helper_fn.owner {
                Some(owner) if scope.is_self_name(qualifier) => {
                    scope.is_self_name(&owner.to_string())
                }
                Some(owner) => is_upper_camel_case(qualifier) && *owner == qualifier,
                None => !is_upper_camel_case(qualifier),
            })
    }

    /// # Returns
    ///
    /// The type that every output of the callable bounds of the callable parameter `name` declares,
    /// as [`FnItem::callable_param_outputs`] holds them, if they agree on one plain type path that
    /// names no type parameter of the fn, as [`pass_through::output_type_path`] finds it, or
    /// [`None`] otherwise.
    fn callable_param_error_type(&self, name: &str) -> Option<SymbolPath> {
        let outputs = self.fn_item.callable_param_outputs.get(name)?;
        let mut error_types = outputs.iter().map(|callable_output| match callable_output {
            CallableOutput::Call { output } | CallableOutput::AsyncCall { output } => {
                pass_through::output_type_path(output, |ident| {
                    self.fn_item.scope.is_generic_param(ident)
                })
                .and_then(|type_path| self.symbol(&type_path.path))
            }
            CallableOutput::Unknown => None,
        });
        let error_type = error_types.next()??;
        error_types
            .all(|other| other.as_ref() == Some(&error_type))
            .then_some(error_type)
    }

    /// # Returns
    ///
    /// The explicit conversion of the value of the error factory that `expr` calls after peeling
    /// `.await` and parentheses, as [`ClosureBindingKind::Closure`] holds it, such as the
    /// conversion into `Outer` of `too_large()` after
    /// `let too_large = || Outer::from(Error::TooLarge);`, or [`None`] if `expr` calls no error
    /// factory or the factory's value isn't converted.
    fn factory_conversion(&self, expr: &syn::Expr) -> Option<Mapping> {
        let syn::Expr::Call(call) = peel_await_and_parens(expr) else {
            return None;
        };
        let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
            return None;
        };
        let path = self.symbol(&expr_path.path)?;
        if path.len() != 1 {
            return None;
        }
        let closure_binding = self.closure_bindings.get(path.last())?;
        if !closure_binding.error_set.is_built() {
            return None;
        }
        let ClosureBindingKind::Closure { conversion, .. } = &closure_binding.kind else {
            return None;
        };
        conversion.clone()
    }

    /// Classifies `helper_call`, the argument of the `Err(..)` at `position` that leaves the fn at
    /// `site`, if it is a helper call given the binding of an `Err(binding)` pattern of a call,
    /// after peeling conversions:
    ///
    /// * A pass-through helper, as [`Self::pass_through_helper`] qualifies it, given the binding
    ///   itself as its error parameter in an `Err(binding)` arm of a `match` or an `if let` on the
    ///   call, unconverted, forwards the call and returns the errors it builds directly.
    /// * Any other helper maps the call's error: into the errors that it builds, as
    ///   [`Self::mapped_err_obligation`] describes, if [`Self::resolve_helper`] resolves it as a
    ///   mapper, or into something unknown, an `EitherUnknown`, otherwise.
    ///
    /// # Returns
    ///
    /// Whether `helper_call` is such a helper call.
    fn record_err_helper_call(
        &mut self,
        helper_call: &syn::Expr,
        position: Position,
        site: Site,
    ) -> bool {
        let built = peel_conversions(helper_call);
        let (path, args) = match built {
            syn::Expr::Call(call) => match peel_parens(&call.func) {
                syn::Expr::Path(expr_path) => (self.symbol(&expr_path.path), &call.args),
                _ => return false,
            },
            syn::Expr::MethodCall(method_call)
                if is_ident_path(peel_parens(&method_call.receiver), "self") =>
            {
                (
                    SymbolPath::parse(&format!("Self::{}", method_call.method)),
                    &method_call.args,
                )
            }
            _ => return false,
        };
        let Some((arg_index, err_binding)) = args
            .iter()
            .enumerate()
            .find_map(|(arg_index, arg)| Some((arg_index, self.err_binding_of(arg)?)))
        else {
            return false;
        };
        let Some(path) = path else {
            return false;
        };
        let is_plain_call = matches!(built, syn::Expr::Call(_))
            && !is_conversion(helper_call)
            && args
                .iter()
                .nth(arg_index)
                .is_some_and(|arg| matches!(peel_parens(arg), syn::Expr::Path(_)));
        if err_binding.is_arm
            && is_plain_call
            && let Some(helper) = self.pass_through_helper(&path)
            && helper.param_index == arg_index
        {
            self.record_bound_forward(err_binding.call_binding, site);
            self.record_built_errors(helper.built, position, site);
            return true;
        }
        let callee = err_binding.call_binding.callee;
        match self.mapped_err_obligation(
            callee.spellings.clone(),
            self.resolve_helper(&path, HelperMode::Mapper),
            is_conversion(helper_call) || site.is_try(),
        ) {
            Some(kind) => {
                let call_position = site.position_or(callee.position);
                self.record_call(kind, call_position, &callee.passed_scopes, site, false);
            }
            None => self.record_either_unknown(callee, format!("`{path}`"), site),
        }
        true
    }

    /// Records the error that the helper call `built` builds as a `HelperError` at `position`, of
    /// the type that [`Self::helper_error_type`] finds with `converts`, if `error_set`, the errors
    /// of `built`, are all unknown and [`Self::helper_callee`] finds its helper. A variable that
    /// [`Self::helper_error_bindings`] binds to such a call records the call's `HelperError`.
    ///
    /// # Returns
    ///
    /// Whether the `HelperError` was recorded.
    fn record_helper_error(
        &mut self,
        built: &syn::Expr,
        error_set: &ErrorSet,
        converts: bool,
        position: Position,
    ) -> bool {
        if !error_set.errors.is_empty() || !error_set.has_unknown {
            return false;
        }
        let bound = match peel_clones(built) {
            syn::Expr::Path(expr_path) => expr_path
                .path
                .get_ident()
                .and_then(|ident| self.helper_error_bindings.get(&ident.to_string())),
            _ => None,
        };
        let (helper, error_type) = if let Some(bound) = bound {
            let error_type = if converts && !self.fn_item.is_anyhow {
                self.fn_item.own_error_type.clone()
            } else {
                bound.error_type.clone()
            };
            (bound.helper.clone(), error_type)
        } else {
            let Some(helper) = self.helper_callee(built) else {
                return false;
            };
            (
                helper.spellings.into_spellings(),
                self.helper_error_type(built, converts),
            )
        };
        self.record(
            ObligationKind::HelperError { helper, error_type },
            position,
            false,
        );
        true
    }

    /// # Returns
    ///
    /// Whether `expr` is an `Err(..)` call that passes on a binding whose forwarding is already
    /// recorded.
    fn is_forwarded_err_call(&self, expr: &syn::Expr) -> bool {
        let syn::Expr::Call(call) = peel_parens(expr) else {
            return false;
        };
        is_err_call(call)
            && err_position(call).is_some_and(|position| self.forwarded_sites.contains(&position))
    }

    /// # Returns
    ///
    /// The callee whose error an enclosing `Err(binding)` pattern binds to an argument of the
    /// variant or the struct that `wrapping` builds, after peeling conversions, such as `load` for
    /// `Error::Load(e)` in an `Err(e)` arm of a `match` on `load()`, or [`None`] if `wrapping`
    /// doesn't build one from such a binding.
    fn wrapped_err_binding_callee(&self, wrapping: &syn::Expr) -> Option<Callee> {
        let wrapped_args: Vec<&syn::Expr> = match peel_conversions(wrapping) {
            syn::Expr::Call(built)
                if call_path_last(built).is_some_and(|last| is_upper_camel_case(&last)) =>
            {
                built.args.iter().collect()
            }
            syn::Expr::Struct(built) => built.fields.iter().map(|field| &field.expr).collect(),
            _ => return None,
        };
        wrapped_args
            .into_iter()
            .find_map(|arg| self.err_binding_callee_of(arg))
    }

    /// # Returns
    ///
    /// The callee whose error an enclosing `Err(binding)` pattern binds to `expr`, as
    /// [`Self::err_binding_of`] finds it, or [`None`] if `expr` isn't such a binding.
    fn err_binding_callee_of(&self, expr: &syn::Expr) -> Option<Callee> {
        self.err_binding_of(expr)
            .map(|err_binding| err_binding.call_binding.callee)
    }

    /// # Returns
    ///
    /// The call whose error an enclosing `Err(binding)` pattern binds to `expr`, after peeling
    /// conversions and `.clone()`, or [`None`] if `expr` isn't such a binding.
    fn err_binding_of(&self, expr: &syn::Expr) -> Option<ErrBinding> {
        let syn::Expr::Path(expr_path) = peel_clones(expr) else {
            return None;
        };
        let ident = expr_path.path.get_ident()?;
        self.err_binding_calls.get(&ident.to_string()).cloned()
    }

    /// # Returns
    ///
    /// The binding of an `Err(binding)` `pat` matched against `scrutinee`, with the call whose
    /// error it binds, or [`None`] if `pat` isn't such a pattern or [`Self::scrutinee_binding`]
    /// finds no call.
    fn err_binding_call(
        &self,
        pat: &syn::Pat,
        scrutinee: &syn::Expr,
    ) -> Option<(String, CallBinding)> {
        let binding = err_binding(pat)?;
        let call_binding = self.scrutinee_binding(scrutinee)?;
        Some((binding, call_binding))
    }

    /// Finds the scrutinee's call if `expr` is a `match` whose value is a binding of its scrutinee,
    /// unchanged: at least one arm returns the name that `kept_binding` finds in its pattern, no
    /// arm before it catches every error, as [`catches_every_error`] decides, and every other arm
    /// diverges. Examples:
    ///
    /// * `match load() { Err(e @ Error::Fatal) => return Err(e), r => r }` keeps the `Result`, with
    ///   [`whole_value_binding`] as `kept_binding`.
    /// * `match load() { Ok(v) => return Ok(v), Err(e) => e }` keeps the error, with
    ///   [`err_binding`] as `kept_binding`.
    ///
    /// # Returns
    ///
    /// The call, or [`None`] if `expr` isn't such a `match` or [`Self::scrutinee_binding`] finds no
    /// call.
    fn kept_binding_match_call(
        &self,
        expr: &syn::Expr,
        kept_binding: fn(&syn::Pat) -> Option<String>,
    ) -> Option<CallBinding> {
        let syn::Expr::Match(expr_match) = peel_parens(expr) else {
            return None;
        };
        let mut has_kept_arm = false;
        let mut is_reached_by_errors = true;
        for arm in &expr_match.arms {
            let is_kept_arm = kept_binding(&arm.pat)
                .is_some_and(|binding| is_ident_path(peel_block_tail(&arm.body), &binding));
            if is_kept_arm {
                if !is_reached_by_errors {
                    return None;
                }
                has_kept_arm = true;
            } else if !is_diverging(&arm.body) {
                return None;
            }
            is_reached_by_errors &= !catches_every_error(arm);
        }
        if !has_kept_arm {
            return None;
        }
        self.scrutinee_binding(&expr_match.expr)
    }

    /// Finds the expression whose `Result` the scrutinee `scrutinee` of a `match`, `if let` or
    /// `let`-`else` holds, after peeling references: a call, such as `load()` in `match &load()`,
    /// or else a variable bound to a call other than a sink call, after peeling `.clone()` too,
    /// such as `r` in `match &r` after `let r = load();`.
    ///
    /// # Type Parameters
    ///
    /// * `'expr` - The lifetime of `scrutinee`.
    ///
    /// # Returns
    ///
    /// The expression, or [`None`] if `scrutinee` is neither.
    fn forwarding_scrutinee<'expr>(&self, scrutinee: &'expr syn::Expr) -> Option<&'expr syn::Expr> {
        let referenced = peel_references(scrutinee);
        if is_call(referenced) {
            return Some(referenced);
        }
        let peeled = peel_clones(referenced);
        let syn::Expr::Path(expr_path) = peeled else {
            return None;
        };
        let name = expr_path.path.get_ident()?.to_string();
        (self.call_bindings.contains_key(&name) && !self.sink_bindings.contains(&name))
            .then_some(peeled)
    }

    /// # Returns
    ///
    /// The callee of the call that [`Self::scrutinee_binding`] finds for `scrutinee`, or [`None`]
    /// if it finds none.
    fn scrutinee_callee(&self, scrutinee: &syn::Expr) -> Option<Callee> {
        self.scrutinee_binding(scrutinee)
            .map(|call_binding| call_binding.callee)
    }

    /// # Returns
    ///
    /// The call of the expression that [`Self::forwarding_scrutinee`] finds for `scrutinee`, with
    /// its error adaptor, or [`None`] if it finds none or the scan can't name its callee. A call
    /// whose callee can't be named, such as `Box::pin(f).await` or `f.map_err(Error::Io)`, gives
    /// the call that its variable is bound to, as [`Self::bound_call`] finds it, with the adaptor
    /// of the expression around the binding's own. A variable's binding is resolved as
    /// [`CallBinding::resolve`] resolves it, for a future if `scrutinee` awaits it.
    fn scrutinee_binding(&self, scrutinee: &syn::Expr) -> Option<CallBinding> {
        let forwarding = self.forwarding_scrutinee(scrutinee)?;
        match forwarding {
            syn::Expr::Path(expr_path) => {
                let ident = expr_path.path.get_ident()?;
                let call_binding = self.call_bindings.get(&ident.to_string())?;
                Some(
                    call_binding
                        .clone()
                        .resolve(is_awaited_scrutinee(scrutinee)),
                )
            }
            _ => self.call_binding_of(forwarding).or_else(|| {
                let call_binding = self.bound_call(forwarding, false)?;
                Some(CallBinding {
                    callee: call_binding.callee,
                    adaptor: self
                        .bound_adaptor(forwarding, false)
                        .compose(call_binding.adaptor),
                    unawaited: None,
                })
            }),
        }
    }

    /// # Returns
    ///
    /// The bindings of the `Err(binding)` patterns of `expr_if`'s `let` expressions, with the calls
    /// whose errors they bind, as [`Self::err_binding_call`] finds them.
    fn if_let_err_bindings(&self, expr_if: &syn::ExprIf) -> Vec<(String, CallBinding)> {
        let_chain(&expr_if.cond)
            .into_iter()
            .filter_map(|expr_let| self.err_binding_call(&expr_let.pat, &expr_let.expr))
            .collect()
    }

    /// Finds the binding of the parameter of the closure that `method_call` takes at `arg_index`,
    /// if the method passes its receiver's error to it, as `.or_else(|e| ..)` and the first closure
    /// of `.map_or_else(|e| .., ..)` do. The parameter binds the error of the receiver's callee,
    /// like an `Err(e)` pattern of a `match` on the receiver, so `Err(e)` in the closure forwards
    /// the callee.
    ///
    /// # Returns
    ///
    /// The binding with the callee, or nothing if the method passes no error to that argument, as
    /// [`passes_receiver_error`] decides, the argument isn't a closure with one plain parameter, a
    /// `let` of the closure's body binds the parameter's name again, or [`Self::scrutinee_binding`]
    /// finds no callee for the receiver.
    fn err_param_bindings(
        &self,
        method_call: &syn::ExprMethodCall,
        arg_index: usize,
    ) -> Vec<(String, CallBinding)> {
        if !passes_receiver_error(method_call, arg_index) {
            return Vec::new();
        }
        let Some(syn::Expr::Closure(closure)) =
            method_call.args.iter().nth(arg_index).map(peel_references)
        else {
            return Vec::new();
        };
        closure_parameter(closure)
            .filter(|binding| !let_bound_names(&closure.body).contains(binding))
            .zip(self.scrutinee_binding(&method_call.receiver))
            .into_iter()
            .collect()
    }

    /// Runs `visit` with `err_bindings` as the calls of their `Err(binding)` patterns, which are
    /// arms of a `match` or an `if let` on the call if `is_arm` is set, and restores the earlier
    /// calls of the same names afterwards.
    fn with_err_bindings(
        &mut self,
        err_bindings: Vec<(String, CallBinding)>,
        is_arm: bool,
        visit: impl FnOnce(&mut Self),
    ) {
        let shadowed: Vec<(String, Option<ErrBinding>)> = err_bindings
            .into_iter()
            .map(|(binding, call_binding)| {
                let err_binding = ErrBinding {
                    call_binding,
                    is_arm,
                };
                let earlier = self.err_binding_calls.insert(binding.clone(), err_binding);
                (binding, earlier)
            })
            .collect();
        visit(self);
        for (binding, earlier) in shadowed.into_iter().rev() {
            restore_binding(&mut self.err_binding_calls, &binding, earlier);
        }
    }

    /// # Returns
    ///
    /// The names that `pat` binds, each bound to a value of a pattern of `scrutinee`. A scrutinee
    /// that is a name gives the origin of the name's value, and the names are untraced if that has
    /// none and `pat` binds the name again.
    fn pattern_bound_names(&self, pat: &syn::Pat, scrutinee: &syn::Expr) -> Vec<BoundName> {
        let names = patterns::idents(pat);
        let origin = match peel_references(scrutinee) {
            syn::Expr::Path(expr_path) if let Some(ident) = expr_path.path.get_ident() => {
                let name = ident.to_string();
                match self.site_origin(peel_references(scrutinee)) {
                    origin if origin != UNTRACED_ORIGIN => {
                        format!("a value bound by a pattern of {origin}")
                    }
                    _ if names.contains(&name) => UNTRACED_ORIGIN.to_owned(),
                    _ => format!("a value bound by a pattern of `{name}`"),
                }
            }
            _ => expr_text::render(scrutinee).map_or_else(
                || "a value bound by a pattern".to_owned(),
                |text| format!("a value bound by a pattern of `{text}`"),
            ),
        };
        let task_result = self.timed_out_result(pat, scrutinee);
        names
            .into_iter()
            .map(|name| {
                let task_result = task_result
                    .as_ref()
                    .filter(|(ok_name, _)| *ok_name == name)
                    .map(|(_, task)| task.clone());
                BoundName {
                    name,
                    origin: origin.clone(),
                    task_result,
                    call_binding: None,
                }
            })
            .collect()
    }

    /// Finds the names that the pattern of the arm of `expr_match` at `arm_index` binds, as
    /// [`Self::pattern_bound_names`] finds them. In a `match` on a call or on a variable bound to
    /// one, as [`Self::scrutinee_binding`] finds it, the name that binds the whole value, as
    /// [`whole_value_binding`] finds it, is bound to the call too, unless an earlier arm catches
    /// every error, as [`catches_every_error`] decides.
    ///
    /// # Returns
    ///
    /// The names, or none if `expr_match` has no arm at `arm_index`.
    fn arm_bound_names(&self, expr_match: &syn::ExprMatch, arm_index: usize) -> Vec<BoundName> {
        let Some((arm, earlier_arms)) = expr_match
            .arms
            .get(..=arm_index)
            .and_then(<[syn::Arm]>::split_last)
        else {
            return Vec::new();
        };
        let mut bound_names = self.pattern_bound_names(&arm.pat, &expr_match.expr);
        if earlier_arms.iter().any(catches_every_error) {
            return bound_names;
        }
        if let Some(binding) = whole_value_binding(&arm.pat)
            && let Some(bound_name) = bound_names
                .iter_mut()
                .find(|bound_name| bound_name.name == binding)
        {
            bound_name.call_binding = self.scrutinee_binding(&expr_match.expr);
        }
        bound_names
    }

    /// Finds the name that the `Ok(name)` pattern `pat` binds to the result of the future that the
    /// scrutinee `scrutinee` runs under a timeout, as [`timed_out_future`] finds it, such as the
    /// `r` of `Ok(r)` in `match timeout(d, async { .. }).await`. The future, without the future
    /// wrappers that [`peel_future_wrappers`] peels and references, is traced as a task is, as
    /// [`Self::task_source`] traces it, unless it is a task's handle, whose timeout's result is the
    /// task's join result.
    ///
    /// # Returns
    ///
    /// [`None`] if `pat` is no such pattern or the future isn't traced, or else a tuple containing:
    ///
    /// * The bound name.
    /// * What the future runs.
    fn timed_out_result(
        &self,
        pat: &syn::Pat,
        scrutinee: &syn::Expr,
    ) -> Option<(String, TaskSource)> {
        let name = ok_binding(pat)?;
        let future = peel_owned_future_wrappers(timed_out_future(peel_references(scrutinee))?);
        let future = peel_references(&future);
        let is_task_handle = is_spawn_call(future)
            || matches!(
                future,
                syn::Expr::Path(expr_path) if expr_path.path.get_ident().is_some_and(
                    |ident| self.spawned_bindings.contains_key(&ident.to_string())
                )
            );
        if is_task_handle {
            return None;
        }
        match self.task_source(future) {
            TaskSource::Unknown => None,
            task => Some((name, task)),
        }
    }

    /// # Returns
    ///
    /// The names that the patterns of the `let` expressions of the condition `cond` of an `if` or a
    /// `while` bind, as [`Self::pattern_bound_names`] finds them.
    fn let_condition_bound_names(&self, cond: &syn::Expr) -> Vec<BoundName> {
        let_chain(cond)
            .into_iter()
            .flat_map(|expr_let| self.pattern_bound_names(&expr_let.pat, &expr_let.expr))
            .collect()
    }

    /// Runs `visit` with the earlier bindings of the names of `bound_names` hidden and each name
    /// bound to a value of its origin, to the result of what its future runs if it has one, as
    /// [`Self::bind_task_result`] binds it, and to its call if it has one, like a `let` binding of
    /// the call, and restores the earlier bindings afterwards.
    fn with_bound_names(&mut self, bound_names: Vec<BoundName>, visit: impl FnOnce(&mut Self)) {
        let hidden: Vec<(String, NameBindings)> = bound_names
            .into_iter()
            .map(|bound_name| {
                let bindings = self.take_bindings(&bound_name.name);
                self.value_origins
                    .insert(bound_name.name.clone(), bound_name.origin);
                if let Some(task) = bound_name.task_result {
                    self.bind_task_result(bound_name.name.clone(), task, BoundAdaptor::None);
                }
                if let Some(call_binding) = bound_name.call_binding {
                    self.call_bindings
                        .insert(bound_name.name.clone(), call_binding);
                }
                (bound_name.name, bindings)
            })
            .collect();
        visit(self);
        for (name, bindings) in hidden.into_iter().rev() {
            self.restore_bindings(name, bindings);
        }
    }

    /// Runs `visit` with each name of `bound_names` bound to a value of its origin, for messages
    /// only, and restores the earlier origins afterwards.
    fn with_value_origins(&mut self, bound_names: Vec<BoundName>, visit: impl FnOnce(&mut Self)) {
        let earlier: Vec<(String, Option<String>)> = bound_names
            .into_iter()
            .map(|bound_name| {
                let earlier = self
                    .value_origins
                    .insert(bound_name.name.clone(), bound_name.origin);
                (bound_name.name, earlier)
            })
            .collect();
        visit(self);
        for (name, origin) in earlier.into_iter().rev() {
            restore_binding(&mut self.value_origins, &name, origin);
        }
    }

    /// Removes the bindings of `name`.
    ///
    /// # Returns
    ///
    /// The removed bindings.
    fn take_bindings(&mut self, name: &str) -> NameBindings {
        NameBindings {
            closure: self.closure_bindings.remove(name),
            fn_path: self.fn_path_bindings.remove(name),
            error: self.error_bindings.remove(name),
            helper_error: self.helper_error_bindings.remove(name),
            unread_builder: self.unread_builder_bindings.remove(name),
            call: self.call_bindings.remove(name),
            spawned: self.spawned_bindings.remove(name),
            scope_result: self.scope_result_bindings.remove(name),
            is_operator: self.operator_bindings.remove(name),
            is_sink: self.sink_bindings.remove(name),
            is_in_place: self.in_place_bindings.remove(name),
            builder: self.builder_bindings.remove(name),
            value_origin: self.value_origins.remove(name),
            err_binding_call: self.err_binding_calls.remove(name),
        }
    }

    /// Replaces the bindings of `name` with `bindings`.
    fn restore_bindings(&mut self, name: String, bindings: NameBindings) {
        restore_binding(&mut self.closure_bindings, &name, bindings.closure);
        restore_binding(&mut self.fn_path_bindings, &name, bindings.fn_path);
        restore_binding(&mut self.error_bindings, &name, bindings.error);
        restore_binding(
            &mut self.helper_error_bindings,
            &name,
            bindings.helper_error,
        );
        restore_binding(
            &mut self.unread_builder_bindings,
            &name,
            bindings.unread_builder,
        );
        restore_binding(&mut self.call_bindings, &name, bindings.call);
        restore_binding(&mut self.builder_bindings, &name, bindings.builder);
        restore_binding(&mut self.value_origins, &name, bindings.value_origin);
        restore_binding(
            &mut self.err_binding_calls,
            &name,
            bindings.err_binding_call,
        );
        restore_binding(&mut self.spawned_bindings, &name, bindings.spawned);
        restore_binding(
            &mut self.scope_result_bindings,
            &name,
            bindings.scope_result,
        );
        if bindings.is_sink {
            self.sink_bindings.insert(name.clone());
        } else {
            self.sink_bindings.remove(&name);
        }
        if bindings.is_operator {
            self.operator_bindings.insert(name.clone());
        } else {
            self.operator_bindings.remove(&name);
        }
        if bindings.is_in_place {
            self.in_place_bindings.insert(name);
        } else {
            self.in_place_bindings.remove(&name);
        }
    }

    /// # Returns
    ///
    /// The callee of `expr`, after peeling conversions, if it calls a helper that builds errors: a
    /// fn path that isn't an error constructor, a `let` closure binding, which is spelled by its
    /// name, a method of `self`, or a method that [`Self::is_error_building_method_call`] accepts.
    fn helper_callee(&self, expr: &syn::Expr) -> Option<Callee> {
        let built = peel_conversions(expr);
        if is_error_constructor(built) {
            return None;
        }
        match built {
            syn::Expr::Call(call) => match peel_parens(&call.func) {
                syn::Expr::Path(expr_path)
                    if let Some(ident) = expr_path.path.get_ident()
                        && self.closure_bindings.contains_key(&ident.to_string()) =>
                {
                    Some(Callee {
                        spellings: CalleeSpellings::new(CalleePath {
                            path: SymbolPath::single(&ident.to_string()),
                            form: CallForm::Local,
                            is_rooted: false,
                        }),
                        position: span::start_position(ident.span()),
                        recursion: Recursion::No,
                        passed_scopes: Vec::new(),
                        declared_return: DeclaredReturn::Unknown,
                    })
                }
                syn::Expr::Path(expr_path) => self.path_callee(&expr_path.path, false),
                _ => None,
            },
            syn::Expr::MethodCall(method_call)
                if is_ident_path(peel_parens(&method_call.receiver), "self")
                    || self.is_error_building_method_call(method_call) =>
            {
                self.callee_of(built)
            }
            _ => None,
        }
    }

    /// # Returns
    ///
    /// Whether `method_call` may build an error from state that the fn holds, rather than pass on
    /// an error it receives: a method other than a conversion, an error adaptor or a value method,
    /// called on a variable bound to a call, on a parameter of the fn, or on a field of `self`,
    /// such as `reader.corrupt(..)`.
    fn is_error_building_method_call(&self, method_call: &syn::ExprMethodCall) -> bool {
        let method = method_call.method.to_string();
        if is_error_adaptor_call(method_call)
            || is_value_method(&method)
            || matches!(method.as_str(), "into" | "to_owned" | "to_string")
        {
            return false;
        }
        match peel_references(&method_call.receiver) {
            syn::Expr::Path(expr_path) => expr_path.path.get_ident().is_some_and(|ident| {
                let name = ident.to_string();
                self.call_bindings.contains_key(&name)
                    || (self.fn_item.param_names.contains(&name)
                        && !self.value_origins.contains_key(&name))
            }),
            syn::Expr::Field(expr_field) => is_ident_path(peel_parens(&expr_field.base), "self"),
            _ => false,
        }
    }

    /// Finds the type of the error that the helper call `helper_call` builds: the fn's own error
    /// type if `converts` is set, or else the return type of the same-file helper fns, if they all
    /// have the same one and it names no type parameter.
    ///
    /// # Returns
    ///
    /// The error type, or [`None`] if it isn't known.
    fn helper_error_type(&self, helper_call: &syn::Expr, converts: bool) -> Option<SymbolPath> {
        if converts {
            return self.fn_item.own_error_type.clone();
        }
        let path = match peel_conversions(helper_call) {
            syn::Expr::Call(call) => match peel_parens(&call.func) {
                syn::Expr::Path(expr_path) => self.symbol(&expr_path.path)?,
                _ => return None,
            },
            syn::Expr::MethodCall(method_call) => {
                SymbolPath::parse(&format!("Self::{}", method_call.method))?
            }
            _ => return None,
        };
        let mut error_types = self.helper_fns(&path).into_iter().map(|helper_fn| {
            pass_through::return_type_path(helper_fn.sig)
                .and_then(|type_path| SymbolPath::from_syn_path(&type_path.path))
        });
        let error_type = error_types.next()??;
        error_types
            .all(|other| other.as_ref() == Some(&error_type))
            .then_some(error_type)
    }

    /// Applies the match-forwarding rule to a `match` on a call, or on a variable bound to one, as
    /// [`Self::forwarding_scrutinee`] finds it:
    ///
    /// * An `Err(binding)` arm, also with a guard, forwards the call as [`Self::forward_binding`]
    ///   describes, or maps its error as [`Self::wrap_binding`] describes.
    /// * A catch-all `result => result?` arm forwards a call whose callee the scan can name, also
    ///   after an arm that catches every error, and its `?` records nothing itself, though
    ///   [`Self::arm_bound_names`] binds `result` to the call.
    fn match_forwarding(&mut self, expr_match: &syn::ExprMatch) {
        let scrutinee = &*expr_match.expr;
        for arm in &expr_match.arms {
            if let syn::Pat::Ident(pat_ident) = &arm.pat
                && pat_ident.subpat.is_none()
                && let syn::Expr::Try(expr_try) = peel_parens(&arm.body)
                && is_ident_path(
                    peel_await_and_parens(&expr_try.expr),
                    &pat_ident.ident.to_string(),
                )
                && self.scrutinee_callee(scrutinee).is_some()
            {
                self.forwarded_sites
                    .insert(span::start_position(expr_try.question_token.span));
                self.classify_scrutinee(scrutinee, self.return_site());
            }
            if let Some(binding) = err_binding(&arm.pat) {
                self.forward_binding(scrutinee, &binding, |binding| {
                    forwarded_binding_sites(&arm.body, binding)
                });
                if let Some((position, wrapping)) = wrapping_err_call(&arm.body, &binding) {
                    self.wrap_binding(scrutinee, position, wrapping);
                }
            }
        }
    }

    /// Applies the match-forwarding rule to `if let Err(binding) = call`, including an `if let`
    /// inside a `&&` let-chain and an `if let` on a variable bound to a call, as
    /// [`Self::forward_binding`] describes.
    fn if_let_forwarding(&mut self, expr_if: &syn::ExprIf) {
        for expr_let in let_chain(&expr_if.cond) {
            let scrutinee = &*expr_let.expr;
            let Some(binding) = err_binding(&expr_let.pat) else {
                continue;
            };
            self.forward_binding(scrutinee, &binding, |binding| {
                block_forwarded_binding_sites(&expr_if.then_branch, binding)
            });
            let wrapping = expr_if
                .then_branch
                .stmts
                .iter()
                .find_map(|stmt| match stmt {
                    syn::Stmt::Expr(expr, _) => wrapping_err_call(expr, &binding),
                    _ => None,
                });
            if let Some((position, wrapping)) = wrapping {
                self.wrap_binding(scrutinee, position, wrapping);
            }
        }
    }

    /// Forwards `scrutinee` like a tail value when `forwarded` finds the places that pass `binding`
    /// on, which then record nothing themselves. The calls of the scrutinee are mapped as the place
    /// maps the binding, as [`Self::passed_binding_mapping`] finds it. A scrutinee whose callee the
    /// scan can't name forwards nothing, so those places are opaque sites.
    ///
    /// # Type Parameters
    ///
    /// * `'expr` - The lifetime of the expression that passes the binding on.
    fn forward_binding<'expr>(
        &mut self,
        scrutinee: &syn::Expr,
        binding: &str,
        forwarded: impl FnOnce(&str) -> Option<ForwardedBinding<'expr>>,
    ) {
        if self.scrutinee_callee(scrutinee).is_none() {
            return;
        }
        let Some(forwarded_binding) = forwarded(binding) else {
            return;
        };
        self.forwarded_sites.extend(forwarded_binding.sites);
        let mapping = match forwarded_binding.passed {
            PassedBinding::Argument { arg } => self.passed_binding_mapping(arg),
            PassedBinding::Context => Mapping::Context,
        };
        let outer_mapping = std::mem::replace(&mut self.binding_mapping, mapping);
        self.classify_scrutinee(scrutinee, self.return_site());
        self.binding_mapping = outer_mapping;
    }

    /// Classifies the expression that [`Self::forwarding_scrutinee`] finds for `scrutinee`, whose
    /// value leaves the fn at `site`, as [`Self::classify_fallible_value`] describes, where it is a
    /// future that the fn runs if `scrutinee` awaits it, as in `match f.await` after
    /// `let f = load().boxed();`.
    fn classify_scrutinee(&mut self, scrutinee: &syn::Expr, site: Site) {
        let Some(forwarding) = self.forwarding_scrutinee(scrutinee) else {
            return;
        };
        self.classify_fallible_value(forwarding, site, is_awaited_scrutinee(scrutinee));
    }

    /// Records that the `Err(wrapping)` at `position` wraps the error of `scrutinee`'s callee, such
    /// as `Err(error) => Err(Error::Cache(error))`. The callee's error is mapped into the errors of
    /// `wrapping`, as [`Self::mapped_err_obligation`] describes, and the `Err(..)` records nothing
    /// itself.
    fn wrap_binding(&mut self, scrutinee: &syn::Expr, position: Position, wrapping: &syn::Expr) {
        let Some(callee) = self.scrutinee_callee(scrutinee) else {
            return;
        };
        let site = self.return_site();
        let Some(kind) = self.mapped_err_obligation(
            callee.spellings,
            self.classify_error(wrapping, HelperMode::Mapper),
            is_conversion(wrapping) || site.is_try(),
        ) else {
            return;
        };
        self.forwarded_sites.insert(position);
        self.record_call(kind, position, &callee.passed_scopes, site, false);
    }

    /// # Returns
    ///
    /// The obligation of `callee`'s error, which an `Err(..)` maps with a mapper whose outcomes
    /// `error_set` holds, with the errors it builds converted into the fn's own error type if
    /// `converts` is set: a `Forward` mapped in [`Mapping::Several`] ways for a mapper with more
    /// than one target, or an `Either` of the errors it builds, as [`ErrorSet::into_mapper`]
    /// decides, or [`None`] if the errors aren't resolved.
    fn mapped_err_obligation(
        &self,
        callee: CalleeSpellings,
        error_set: ErrorSet,
        converts: bool,
    ) -> Option<ObligationKind> {
        match error_set.into_mapper(HelperMode::Mapper)? {
            Mapper::Several { built, has_unnamed } => Some(ObligationKind::Forward {
                callee,
                mapping: Mapping::Several {
                    built: self.convert_mapped(built, converts),
                    has_unnamed,
                },
            }),
            Mapper::Errors { errors } => Some(ObligationKind::Either {
                callee,
                errors: self.convert_mapped(errors, converts),
            }),
            Mapper::Identity
            | Mapper::Conversion { .. }
            | Mapper::PassThrough { .. }
            | Mapper::Unknown { .. } => None,
        }
    }

    /// Finds where the value of the binding `name` leaves its scope in `stmts`, the statements
    /// after the binding: at the first `name?`, or at the scope's return site for a `return name`
    /// or a tail `name`, each under the adaptors that [`peel_forwarding_adaptors`] peels, outside
    /// nested scopes and the scopes where a later binding of `name` hides it, as
    /// [`BindingExitFinder`] describes. The rendering of the operand of a `?` found is recorded in
    /// [`Self::try_operand_texts`]. The value is awaited on its way out if one of these, or a `let`
    /// that passes the binding on, awaits it, as [`awaits_forwarded`] decides.
    ///
    /// If `rejects_context` is set, a value that leaves under `.context(..)` or
    /// `.with_context(..)`, as [`has_context_adaptor`] decides, doesn't leave the scope, as for a
    /// call of a `let` closure whose errors the adaptor keeps to the closure.
    ///
    /// # Returns
    ///
    /// Where the value leaves, or [`None`] if the value doesn't leave the scope.
    fn binding_exit_site(
        &mut self,
        name: &str,
        stmts: &[syn::Stmt],
        rejects_context: bool,
    ) -> Option<BindingExit> {
        let mut exit_finder = BindingExitFinder {
            name,
            question_position: None,
            question_operand_text: None,
            is_returned: false,
            is_context_mapped: false,
            is_awaited: false,
        };
        let is_rebound = exit_finder.visit_stmts_until_rebound(stmts);
        let tail = match stmts.last() {
            Some(syn::Stmt::Expr(tail, None))
                if !is_rebound && is_ident_path(peel_forwarding_adaptors(tail), name) =>
            {
                Some(tail)
            }
            _ => None,
        };
        if rejects_context
            && (exit_finder.is_context_mapped || tail.is_some_and(has_context_adaptor))
        {
            return None;
        }
        let is_awaited = exit_finder.is_awaited || tail.is_some_and(awaits_forwarded);
        if let Some(question_position) = exit_finder.question_position {
            if let Some(text) = exit_finder.question_operand_text {
                self.try_operand_texts.insert(question_position, text);
            }
            return Some(BindingExit {
                site: Site::Try { question_position },
                is_awaited,
            });
        }
        (exit_finder.is_returned || tail.is_some()).then(|| BindingExit {
            site: self.return_site(),
            is_awaited,
        })
    }

    /// # Returns
    ///
    /// The site where a `return` value leaves the fn: the site of the in-place closure being
    /// visited, if any, or else [`Site::Tail`].
    fn return_site(&self) -> Site {
        self.in_place_return_site.unwrap_or(Site::Tail)
    }

    /// Runs `visit` inside `nested_scope`, where `?` and `return` don't leave the fn.
    fn with_nested_scope(&mut self, nested_scope: NestedScope, visit: impl FnOnce(&mut Self)) {
        let outer_return_site = self.in_place_return_site.take();
        self.nested_scopes.push(nested_scope);
        self.literal_error_nesting += 1;
        visit(self);
        self.literal_error_nesting -= 1;
        self.nested_scopes.pop();
        self.in_place_return_site = outer_return_site;
    }

    /// Records the binding of `name` with `let name = init;`, or with `let name: T = init;` if
    /// `is_typed` is set, to the call whose `Result` or error `init` passes on, if there is one:
    ///
    /// * A call binds `name` to the call, with the error adaptor that maps the call's error, such
    ///   as `.map_err(..)` or `.context(..)`, unless it is a sink call, such as `.collect()`, and
    ///   `is_typed` is set, as [`Self::let_call_binding`] finds it. A sink call is also recorded in
    ///   [`Self::sink_bindings`].
    /// * A variable bound to a call other than a sink call, such as `r` in `let s = r;`, binds
    ///   `name` to the call too, also behind future wrappers, as in `let s = Box::pin(r);`, with
    ///   the binding of a use that doesn't run it as a future, as [`Self::with_unawaited_binding`]
    ///   adds it.
    /// * A `match` that passes a call's `Result` or error on, as [`Self::kept_binding_match_call`]
    ///   finds it, binds `name` to the call or to its error.
    fn record_call_binding(&mut self, name: String, init: &syn::Expr, is_typed: bool) {
        if is_call(init)
            && !(is_typed && is_sink_call(init))
            && let Some(call_binding) = self.let_call_binding(init)
        {
            if is_sink_call(init) {
                self.sink_bindings.insert(name.clone());
            }
            self.call_bindings.insert(name, call_binding);
        } else if let syn::Expr::Path(expr_path) = &*peel_future_wrappers(init)
            && let Some(ident) = expr_path.path.get_ident()
            && !self.sink_bindings.contains(&ident.to_string())
            && let Some(call_binding) = self.call_bindings.get(&ident.to_string()).cloned()
        {
            let call_binding = if future_wrapper_operand(init).is_some() {
                self.with_unawaited_binding(call_binding.resolve(true), init)
            } else {
                call_binding
            };
            self.call_bindings.insert(name, call_binding);
        } else if let Some(call_binding) = self.kept_binding_match_call(init, whole_value_binding) {
            self.call_bindings.insert(name, call_binding);
        } else if let Some(call_binding) = self.kept_binding_match_call(init, err_binding) {
            let err_binding = ErrBinding {
                call_binding,
                is_arm: false,
            };
            self.err_binding_calls.insert(name, err_binding);
        }
    }

    /// Binds `name` to the result of a traced task that runs `task`, mapped by `adaptor`: to the
    /// closure or the async block in [`Self::scope_result_bindings`], or to the call in
    /// [`Self::call_bindings`], with `adaptor` composed over the call's own. An unknown task binds
    /// nothing.
    fn bind_task_result(&mut self, name: String, task: TaskSource, adaptor: BoundAdaptor) {
        match task {
            TaskSource::Scope { position } => {
                self.scope_result_bindings
                    .insert(name, ScopeResult { position, adaptor });
            }
            TaskSource::Call { call_binding } => {
                let call_binding = CallBinding {
                    adaptor: adaptor.compose(call_binding.adaptor),
                    ..call_binding
                };
                self.call_bindings.insert(name, call_binding);
            }
            TaskSource::Unknown => {}
        }
    }

    /// # Returns
    ///
    /// The binding that the initializer `local_init` keeps for `name` in `let name = init;`, where
    /// `init` is a future wrapper, as [`future_wrapper_operand`] matches it, around `name` itself,
    /// as in `let fut = std::pin::pin!(fut);`: the task that `name` is a handle of, the call that
    /// `name` is bound to, unless it is a sink call, or the callable parameter `name`, with the
    /// binding of a use that doesn't run it as a future, as [`Self::with_unawaited_binding`] adds
    /// it. It is read before the `let` replaces the bindings of `name`, and is [`None`] if the
    /// `let` has an `else`, if `init` is no such wrapper or if `name` is bound to none of these.
    fn rewrapped_binding(
        &self,
        name: &str,
        local_init: &syn::LocalInit,
    ) -> Option<RewrappedBinding> {
        if local_init.diverge.is_some() {
            return None;
        }
        let init = &*local_init.expr;
        future_wrapper_operand(init)?;
        let unwrapped = peel_future_wrappers(init);
        let syn::Expr::Path(expr_path) = &*unwrapped else {
            return None;
        };
        if !expr_path.path.is_ident(name) {
            return None;
        }
        if let Some(spawned_task) = self.spawned_bindings.get(name) {
            return Some(RewrappedBinding::SpawnedTask(spawned_task.clone()));
        }
        if let Some(call_binding) = self.call_bindings.get(name) {
            return (!self.sink_bindings.contains(name)).then(|| {
                RewrappedBinding::Call(
                    self.with_unawaited_binding(call_binding.clone().resolve(true), init),
                )
            });
        }
        let call_binding = CallBinding::unadapted(self.callable_param_callee(&expr_path.path)?);
        Some(RewrappedBinding::Call(
            self.with_unawaited_binding(call_binding, init),
        ))
    }

    /// # Returns
    ///
    /// The task that the initializer `init` of a `let` spawns, if it is a spawn call, also behind
    /// future wrappers, as [`peel_future_wrappers`] peels them, or [`None`] otherwise. The task is
    /// traced if [`spawn_task_arg`] traces the call.
    fn spawned_task(&self, init: &syn::Expr) -> Option<SpawnedTask> {
        let unwrapped = peel_future_wrappers(init);
        if !is_spawn_call(&unwrapped) {
            return None;
        }
        Some(SpawnedTask {
            task_source: spawn_task_arg(&unwrapped).map(|arg| self.task_source(arg)),
        })
    }

    /// Records the binding of `name` to `closure` with `let name = closure;`. The tail callees of a
    /// closure that declares a return type that isn't a `Result`, as
    /// [`Self::closure_declares_no_result`] decides, are declared to return no `Result`.
    fn record_closure_binding(&mut self, name: String, closure: &syn::ExprClosure) {
        let value_error_set = self.value_errors(closure_result(closure));
        let mut error_set = ErrorSet::default();
        let mut mapper_error_set = ErrorSet::default();
        self.with_bound_names(closure_bound_names(closure, None), |body_scanner| {
            body_scanner.with_value_bindings(&closure.body, |body_scanner| {
                error_set = body_scanner.classify_error(&closure.body, HelperMode::Off);
                mapper_error_set =
                    body_scanner.outcome_errors(closure_outcome_leaves(closure), HelperMode::Off);
            });
        });
        let declares_no_result = self.closure_declares_no_result(closure);
        let tail_callee = |callee: Option<Callee>| {
            callee.map(|callee| Callee {
                declared_return: if declares_no_result {
                    DeclaredReturn::NotResult
                } else {
                    callee.declared_return
                },
                ..callee
            })
        };
        let closure_binding = ClosureBinding {
            kind: ClosureBindingKind::Closure {
                position: closure_position(closure),
                value_errors: (!value_error_set.has_value)
                    .then(|| value_error_set.into_resolved_errors())
                    .flatten(),
                conversion: self.explicit_conversion(&closure.body),
            },
            error_set,
            mapper_error_set,
            tail_callee: tail_callee(self.callee_of(closure_result(closure))),
            future_tail_callee: tail_callee(self.callee_in(closure_result(closure), true)),
        };
        self.facts.closure_names.insert(name.clone());
        self.closure_bindings.insert(name, closure_binding);
    }

    /// # Returns
    ///
    /// The fn path that the initializer `init` of a `let` binds, after peeling references, or
    /// [`None`] if it binds no fn path. A fn path is a path whose last segment starts with a
    /// lowercase letter or `_`, and that is qualified, such as `Self::load`, or isn't `self`, a
    /// parameter of the fn or a local binding. A name bound to a fn path binds that fn path too. A
    /// callable parameter and a `let` closure binding aren't fn paths, and neither is a type's
    /// constructor fn that [`Self::constructor_path_binding`] binds as a closure, which `let`
    /// checks first.
    fn fn_path_binding(&self, init: &syn::Expr) -> Option<FnPathBinding> {
        let syn::Expr::Path(expr_path) = peel_references(init) else {
            return None;
        };
        let path = &expr_path.path;
        if let Some(ident) = path.get_ident()
            && expr_path.qself.is_none()
            && let Some(fn_path_binding) = self.fn_path_bindings.get(&ident.to_string())
        {
            return Some(fn_path_binding.clone());
        }
        let last = path.segments.last()?.ident.to_string();
        if !last.starts_with(|first: char| first.is_lowercase() || first == '_') {
            return None;
        }
        let is_qualified = expr_path.qself.is_some() || path.segments.len() > 1;
        let is_local_name = last == "self" || self.is_local_binding(&last);
        if !is_qualified && is_local_name {
            return None;
        }
        Some(FnPathBinding {
            callee: self.callee_path(path)?,
            text: expr_text::expr_path_text(expr_path),
        })
    }

    /// # Returns
    ///
    /// The binding that the initializer `init` of a `let` binds, after peeling references, if it is
    /// the path of a type's constructor fn, as [`Self::is_type_constructor_path`] decides, such as
    /// `DecodeError::new`, other than a conversion fn, as [`is_conversion_fn`] matches it, or a
    /// name bound to such a path. Such a path is followed as the closure `|..| Type::ctor(..)`: its
    /// errors are those that [`Self::classify_constructor`] builds for the call, and its tail
    /// callee is the path. It is [`None`] for any other initializer.
    fn constructor_path_binding(&self, init: &syn::Expr) -> Option<ClosureBinding> {
        let init = peel_references(init);
        let syn::Expr::Path(expr_path) = init else {
            return None;
        };
        if expr_path.qself.is_some() {
            return None;
        }
        if let Some(ident) = expr_path.path.get_ident() {
            return self
                .closure_bindings
                .get(&ident.to_string())
                .filter(|closure_binding| {
                    matches!(closure_binding.kind, ClosureBindingKind::ConstructorPath)
                })
                .cloned();
        }
        if is_conversion_fn(init) {
            return None;
        }
        let path = self.symbol(&expr_path.path)?;
        if !self.is_type_constructor_path(&path) {
            return None;
        }
        let error_set = self.classify_constructor(&path, HelperMode::Off);
        Some(ClosureBinding {
            kind: ClosureBindingKind::ConstructorPath,
            mapper_error_set: error_set.clone(),
            error_set,
            tail_callee: self.path_callee(&expr_path.path, false),
            future_tail_callee: self.path_callee(&expr_path.path, true),
        })
    }

    /// # Returns
    ///
    /// Whether `expr`, after peeling error adaptors, calls a `let` binding of a fn path by its
    /// name, as [`Self::fn_path_bindings`] holds them.
    fn is_fn_path_binding_call(&self, expr: &syn::Expr) -> bool {
        let syn::Expr::Call(call) = peel_error_adaptors(expr) else {
            return false;
        };
        let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
            return false;
        };
        expr_path
            .path
            .get_ident()
            .is_some_and(|ident| self.fn_path_bindings.contains_key(&ident.to_string()))
    }

    /// Records the binding of `name` to the builder of the error that `init` builds, with
    /// `let name = init;`, if the scan can't read the builder's body, as [`Self::unread_builder`]
    /// finds it.
    fn bind_unread_builder(&mut self, name: &str, init: &syn::Expr) {
        if let Some(builder) = self.unread_builder(init) {
            self.unread_builder_bindings
                .insert(name.to_owned(), builder);
        }
    }

    /// Records the binding of `name` to the error that the call `init` of `helper` may build, with
    /// `let name = init;`: the errors of an error-building helper or an error factory, as
    /// [`Self::resolve_helper`] resolves them, or else the helper's error, as
    /// [`Self::helper_error_bindings`] holds it.
    ///
    /// # Returns
    ///
    /// What `name` is bound to: [`HelperBinding::ErrorOrResult`] for an error factory, whose value
    /// may be a constructor call that returns a `Result`, and for any other helper that isn't
    /// error-building, so the caller binds `name` to the call too.
    fn record_helper_binding(
        &mut self,
        name: String,
        init: &syn::Expr,
        helper: Callee,
    ) -> HelperBinding {
        if let Some(errors) = self
            .classify_error(init, HelperMode::Builder)
            .into_resolved_errors()
        {
            let error_set = ErrorSet {
                errors,
                ..ErrorSet::default()
            };
            self.error_bindings.insert(name, error_set);
            let is_factory_call = matches!(
                peel_conversions(init),
                syn::Expr::Call(call) if self.named_closure_binding(&call.func).is_some()
            );
            return if is_factory_call {
                HelperBinding::ErrorOrResult
            } else {
                HelperBinding::Error
            };
        }
        let helper_error = HelperErrorBinding {
            helper: helper.spellings.into_spellings(),
            error_type: self.helper_error_type(init, false),
        };
        self.helper_error_bindings.insert(name, helper_error);
        HelperBinding::ErrorOrResult
    }

    /// Records the binding of `local` to a closure, also behind the future wrappers that
    /// [`peel_borrowed_future_wrappers`] peels, as in `let c = Box::new(|| load());`, a type's
    /// constructor fn, as [`Self::constructor_path_binding`] finds it, a spawned task, the result
    /// of a traced task, as [`Self::joined_task`] finds it and [`Self::bind_task_result`] binds it,
    /// a fn path, as [`Self::fn_path_binding`] finds it, a query builder, an error that a
    /// constructor or a helper builds, an operator expression, as [`is_operator_expr`] decides, or
    /// a call, as [`Self::record_call_binding`] describes, and the origin of every name its pattern
    /// binds. A call of a `let` binding of a fn path, and a value that is always `Ok(..)`, as
    /// [`is_always_ok`] decides, bind the name in [`Self::in_place_bindings`]. The `Err(binding)`
    /// of a `let`-`else` on a call binds the call's error, as [`Self::bind_pattern_local`]
    /// describes. If `is_in_place` is set, the initializer is an in-place scope that ran at its
    /// site, so the name is bound in [`Self::in_place_bindings`], and so is a name that such a
    /// binding of the name passes on, as [`passes_binding_on`] decides. A spawn call, also behind
    /// future wrappers, as [`peel_future_wrappers`] peels them, binds a spawned task. A call of a
    /// constructor fn such as `T::new(..)`, or of an error factory such as `too_large()` after
    /// `let too_large = || Error::TooLarge;`, is bound as both an error and a call, since the scan
    /// can't tell whether it returns an error or a `Result`. A future wrapper, as
    /// [`future_wrapper_operand`] matches it, around the name itself, as in
    /// `let fut = std::pin::pin!(fut);`, keeps the task or the call that
    /// [`Self::rewrapped_binding`] finds. Any other future wrapper, also awaited, as in
    /// `let r = Box::pin(load()).await;`, binds the name as the future it wraps, as
    /// [`Self::record_call_binding`] describes, unless it wraps an async block of the body, which
    /// binds no call. `Box::new(..)` around anything else is a conversion too, so it binds as what
    /// it boxes. A type annotation, as in `let r: Result<..> = load();`, changes the binding only
    /// as [`Self::record_call_binding`] describes. A new binding of a name replaces any earlier
    /// one.
    ///
    /// # Returns
    ///
    /// The names that `local` binds, each with the earlier bindings it replaced.
    fn bind_local(&mut self, local: &syn::Local, is_in_place: bool) -> Vec<(String, NameBindings)> {
        if let syn::Pat::Ident(pat_ident) = peel_pat_type(&local.pat)
            && let Some(local_init) = &local.init
        {
            let name = pat_ident.ident.to_string();
            let is_typed = matches!(local.pat, syn::Pat::Type(_));
            let fn_path_binding = self.fn_path_binding(&local_init.expr);
            let constructor_path_binding = self.constructor_path_binding(&local_init.expr);
            let rewrapped_binding = self.rewrapped_binding(&name, local_init);
            let task_result = local_init
                .diverge
                .is_none()
                .then(|| self.joined_task(&local_init.expr))
                .flatten();
            let earlier_bindings = self.take_bindings(&name);
            let continues_in_place =
                earlier_bindings.is_in_place && passes_binding_on(local, &name);
            let replaced = vec![(name.clone(), earlier_bindings)];
            self.value_origins
                .insert(name.clone(), bound_from(&name, &local_init.expr));
            let init = peel_parens(&local_init.expr);
            let awaited_init = peel_await_and_parens(init);
            let is_immutable = local_init.diverge.is_none() && is_immutable_ident(&local.pat);
            if is_in_place || continues_in_place || (is_immutable && is_always_ok(init)) {
                self.in_place_bindings.insert(name);
            } else if let Some(RewrappedBinding::SpawnedTask(spawned_task)) = rewrapped_binding {
                self.spawned_bindings.insert(name, spawned_task);
            } else if let Some(spawned_task) = self.spawned_task(init) {
                self.spawned_bindings.insert(name, spawned_task);
            } else if let Some((task, adaptor)) = task_result {
                self.bind_task_result(name, task, adaptor);
            } else if let syn::Expr::Closure(closure) = peel_borrowed_future_wrappers(init) {
                self.record_closure_binding(name, closure);
            } else if let Some(RewrappedBinding::Call(call_binding)) = rewrapped_binding {
                self.call_bindings.insert(name, call_binding);
            } else if local_init.diverge.is_none()
                && future_wrapper_operand(awaited_init).is_some()
                && (!is_conversion(awaited_init) || wrapped_future(awaited_init, true).is_none())
            {
                if wrapped_future(awaited_init, true).is_some() {
                    self.record_call_binding(name, init, is_typed);
                }
            } else if let Some(closure_binding) = constructor_path_binding {
                self.closure_bindings.insert(name, closure_binding);
            } else if let Some(fn_path_binding) = fn_path_binding {
                self.fn_path_bindings.insert(name, fn_path_binding);
            } else if self.is_fn_path_binding_call(init) {
                self.in_place_bindings.insert(name);
            } else if let Some(builder_type) = self.builder_type(init) {
                self.builder_bindings.insert(name, builder_type);
            } else if is_error_constructor(init)
                && let Some(errors) = self
                    .classify_error(init, HelperMode::Off)
                    .into_resolved_errors()
                && !errors.is_empty()
            {
                let error_set = ErrorSet {
                    errors,
                    ..ErrorSet::default()
                };
                self.error_bindings.insert(name.clone(), error_set);
                self.bind_unread_builder(&name, init);
                if let Some(callee) = self.constructor_call_callee(local_init) {
                    self.call_bindings
                        .insert(name, CallBinding::unadapted(callee));
                }
            } else if is_immutable && is_operator_expr(init) {
                self.operator_bindings.insert(name);
            } else if let Some(helper) = self.helper_callee(init) {
                self.bind_unread_builder(&name, init);
                if matches!(
                    self.record_helper_binding(name.clone(), init, helper),
                    HelperBinding::ErrorOrResult
                ) && local_init.diverge.is_none()
                {
                    self.record_call_binding(name, init, is_typed);
                }
            } else if local_init.diverge.is_none() {
                self.record_call_binding(name, init, is_typed);
            }
            return replaced;
        }
        self.bind_pattern_local(local)
    }

    /// Records the origin of every name that the pattern of `local`, which isn't a single name with
    /// an initializer, binds, as [`Self::pattern_bound_names`] finds it. The `Err(binding)` of a
    /// `let`-`else` on a call binds the call's error.
    ///
    /// # Returns
    ///
    /// The names that `local` binds, each with the earlier bindings it replaced.
    fn bind_pattern_local(&mut self, local: &syn::Local) -> Vec<(String, NameBindings)> {
        let bound_names = local.init.as_ref().map_or_else(
            || {
                patterns::idents(&local.pat)
                    .into_iter()
                    .map(|name| BoundName {
                        name,
                        origin: UNTRACED_ORIGIN.to_owned(),
                        task_result: None,
                        call_binding: None,
                    })
                    .collect()
            },
            |local_init| self.pattern_bound_names(&local.pat, &local_init.expr),
        );
        let replaced = bound_names
            .into_iter()
            .map(|bound_name| {
                let bindings = self.take_bindings(&bound_name.name);
                self.value_origins
                    .insert(bound_name.name.clone(), bound_name.origin);
                (bound_name.name, bindings)
            })
            .collect();
        if let Some(local_init) = &local.init
            && local_init.diverge.is_some()
            && let Some((binding, call_binding)) =
                self.err_binding_call(peel_pat_type(&local.pat), &local_init.expr)
        {
            let err_binding = ErrBinding {
                call_binding,
                is_arm: false,
            };
            self.err_binding_calls.insert(binding, err_binding);
        }
        replaced
    }

    /// # Returns
    ///
    /// Whether `expr` runs a scope in place: an async block awaited directly, also behind a future
    /// wrapper, as [`awaited_async_block`] finds it, a call that runs a closure in place, as
    /// [`in_place_closure`] finds it, or a call of a `let` closure by name, as
    /// [`Self::called_let_closure`] finds it.
    fn is_in_place_scope(&self, expr: &syn::Expr) -> bool {
        awaited_async_block(expr).is_some()
            || matches!(
                peel_parens(expr),
                syn::Expr::Call(call) if in_place_closure(call).is_some()
            )
            || self.is_let_closure_call(expr)
    }

    /// # Returns
    ///
    /// Whether `expr` calls a `let` closure by name, as [`Self::called_let_closure`] finds it.
    fn is_let_closure_call(&self, expr: &syn::Expr) -> bool {
        matches!(
            peel_parens(expr),
            syn::Expr::Call(call) if self.called_let_closure(call).is_some()
        )
    }

    /// Records each callable parameter of the fn that a call of `name` with `args` passes by name,
    /// also behind references and the future wrappers that [`peel_future_wrappers`] peels, as a
    /// nested callee if `name` is a spawn fn that [`known_apis::SPAWN_FNS`] or
    /// [`known_apis::RUN_ELSEWHERE_FNS`] lists, since the task it runs is part of the fn.
    fn record_spawned_params(
        &mut self,
        name: &str,
        args: &syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
    ) {
        if !known_apis::SPAWN_FNS.contains(&name) && !known_apis::RUN_ELSEWHERE_FNS.contains(&name)
        {
            return;
        }
        for arg in args {
            let unwrapped = peel_future_wrappers(peel_references(arg));
            if let syn::Expr::Path(expr_path) = &*unwrapped
                && let Some(callee) = self.callable_param_callee(&expr_path.path)
            {
                self.facts
                    .nested_callees
                    .insert(callee.spellings.primary().clone());
            }
        }
    }

    /// Visits a sequence of statements, after finding the site where the value of each `let`
    /// binding of an in-place scope, such as `let x = async { .. }.await;` or `let x = inner(1);`
    /// of a `let` closure `inner`, as [`Self::is_in_place_scope`] decides, or of a plain block
    /// bound to a name that can't be assigned again, such as `let x = { .. };`, as
    /// [`binds_plain_block`] decides, leaves the sequence. The value of a `let` closure's call or
    /// of a plain block that leaves under `.context(..)` or `.with_context(..)` doesn't leave it,
    /// as [`Self::binding_exit_site`] describes, so the binding stays bound to the call or the
    /// block.
    fn visit_stmts(&mut self, stmts: &[syn::Stmt]) {
        for (index, stmt) in stmts.iter().enumerate() {
            if let syn::Stmt::Local(local) = stmt
                && let syn::Pat::Ident(pat_ident) = peel_pat_type(&local.pat)
                && let Some(local_init) = &local.init
                && local_init.diverge.is_none()
                && (binds_plain_block(local) || self.is_in_place_scope(&local_init.expr))
                && let Some(binding_exit) = self.binding_exit_site(
                    &pat_ident.ident.to_string(),
                    stmts.get(index + 1..).unwrap_or_default(),
                    binds_plain_block(local) || self.is_let_closure_call(&local_init.expr),
                )
            {
                if let Site::Try { question_position } = binding_exit.site {
                    self.in_place_try_exit_origins.insert(
                        question_position,
                        bound_from(&pat_ident.ident.to_string(), &local_init.expr),
                    );
                }
                self.in_place_let_sites
                    .insert(span::start_position(local.let_token.span), binding_exit);
            }
            self.visit_stmt(stmt);
        }
    }
}

impl<'node> Visit<'node> for BodyScanner<'_, '_> {
    /// Visits the statements, as [`Self::visit_stmts`] describes. The bindings of the names that
    /// the block's own `let` statements bind end with the block, so that a later use of a name, or
    /// a message about it, refers to the outer binding.
    ///
    /// # Panics
    ///
    /// Panics if the frame of replaced bindings that it pushes is gone after its statements, which
    /// the balanced pushes and pops of the scan rule out.
    fn visit_block(&mut self, block: &'node syn::Block) {
        self.block_replaced_bindings.push(Vec::new());
        self.visit_stmts(&block.stmts);
        let replaced = self
            .block_replaced_bindings
            .pop()
            .expect("`visit_block` pushed a frame");
        self.restore_replaced_bindings(replaced);
    }

    /// Visits a closure as a nested scope, whose value records nested callees only, and nothing if
    /// the closure declares a return type that isn't a `Result`. Its parameters hide the earlier
    /// bindings of their names, and bind values of the origin that the call it is passed to gives
    /// them, or the error that the call passes to them.
    fn visit_expr_closure(&mut self, closure: &'node syn::ExprClosure) {
        let context = self
            .closure_contexts
            .get(&closure_position(closure))
            .cloned();
        let returns_option = closure_returns_option(closure)
            || context
                .as_ref()
                .is_some_and(|context| context.returns_option);
        let bound_names = closure_bound_names(
            closure,
            context
                .as_ref()
                .map(|context| context.param_origin.as_str()),
        );
        let err_bindings = context.map_or_else(Vec::new, |context| context.err_param_bindings);
        let nested_scope = NestedScope {
            kind: NestedScopeKind::Closure,
            returns_option,
            declares_no_result: self.closure_declares_no_result(closure),
        };
        self.with_nested_scope(nested_scope, |body_scanner| {
            body_scanner.with_bound_names(bound_names, |body_scanner| {
                body_scanner.with_err_bindings(err_bindings, false, |body_scanner| {
                    syn::visit::visit_expr_closure(body_scanner, closure);
                    if nested_scope.declares_no_result {
                        return;
                    }
                    body_scanner.with_value_bindings(&closure.body, |body_scanner| {
                        body_scanner.classify_fallible(closure_result(closure), Site::Tail);
                    });
                });
            });
        });
    }

    /// Visits an async block as a nested scope, whose value records nested callees only.
    fn visit_expr_async(&mut self, expr_async: &'node syn::ExprAsync) {
        let nested_scope = NestedScope {
            kind: NestedScopeKind::AsyncBlock,
            returns_option: block_returns_option(&expr_async.block),
            declares_no_result: false,
        };
        self.with_nested_scope(nested_scope, |body_scanner| {
            syn::visit::visit_expr_async(body_scanner, expr_async);
            body_scanner.classify_block_value(&expr_async.block, Site::Tail);
        });
    }

    fn visit_expr_try_block(&mut self, expr_try_block: &'node syn::ExprTryBlock) {
        let nested_scope = NestedScope {
            kind: NestedScopeKind::TryBlock,
            returns_option: block_returns_option(&expr_try_block.block),
            declares_no_result: false,
        };
        self.with_nested_scope(nested_scope, |body_scanner| {
            syn::visit::visit_expr_try_block(body_scanner, expr_try_block);
        });
    }

    /// Nested items are checked by the item walk on their own.
    fn visit_item(&mut self, _item: &'node syn::Item) {}

    /// Patterns are skipped, except for match guards: an `Err(Error::X) => ..` arm neither returns
    /// nor mentions `Error::X`.
    fn visit_pat(&mut self, pat: &'node syn::Pat) {
        if let syn::Pat::Guard(pat_guard) = pat {
            self.visit_expr(&pat_guard.guard);
        }
    }

    /// Records the bindings of the `let`, as [`Self::bind_local`] describes, after visiting the
    /// initializer, with the `let` bindings of the blocks around the initializer's value, or around
    /// the value of the closure it is, also behind the future wrappers that
    /// [`peel_borrowed_future_wrappers`] peels, in effect. An in-place scope whose value leaves the
    /// scope later, as [`Self::binding_exit_site`] finds it, also runs at the current depth, with
    /// its value leaving at that site, as a future that the fn runs if the binding is awaited on
    /// its way out. The names that the `let` binds stay bound until the enclosing block ends.
    fn visit_local(&mut self, local: &'node syn::Local) {
        syn::visit::visit_local(self, local);
        let let_position = span::start_position(local.let_token.span);
        let in_place_site = self.in_place_let_sites.remove(&let_position);
        if let Some(binding_exit) = in_place_site
            && let Some(local_init) = &local.init
        {
            self.classify_in_place_binding(&local_init.expr, binding_exit);
            self.in_place_lets.insert(let_position);
        }
        let value_replaced = local.init.as_ref().map_or_else(Vec::new, |local_init| {
            match peel_borrowed_future_wrappers(&local_init.expr) {
                syn::Expr::Closure(closure) => self.bind_value_lets(&closure.body),
                init => self.bind_value_lets(init),
            }
        });
        let mut replaced = self.bind_local(local, in_place_site.is_some());
        for (name, bindings) in value_replaced.into_iter().rev() {
            if let Some((_, earlier)) = replaced
                .iter_mut()
                .find(|(replaced_name, _)| *replaced_name == name)
            {
                *earlier = bindings;
            } else {
                self.take_bindings(&name);
                self.restore_bindings(name, bindings);
            }
        }
        if let Some(block_replaced) = self.block_replaced_bindings.last_mut() {
            add_earliest_bindings(block_replaced, replaced);
        }
    }

    /// Records the assignment, as [`Self::record_assignment`] describes.
    fn visit_expr_assign(&mut self, expr_assign: &'node syn::ExprAssign) {
        self.record_assignment(expr_assign);
        syn::visit::visit_expr_assign(self, expr_assign);
    }

    /// A `for` loop calls `IntoIterator::into_iter` and `Iterator::next`, so both are mentions. The
    /// names its pattern binds are items of the iterator while its body is visited.
    fn visit_expr_for_loop(&mut self, expr_for_loop: &'node syn::ExprForLoop) {
        for implicit_call in ["into_iter", "next"] {
            self.facts
                .mentions
                .insert(SymbolPath::single(implicit_call));
        }
        for attr in &expr_for_loop.attrs {
            self.visit_attribute(attr);
        }
        self.visit_expr(&expr_for_loop.expr);
        let origin = format!("an item of {}", self.origin_of(&expr_for_loop.expr));
        let bound_names = patterns::idents(&expr_for_loop.pat)
            .into_iter()
            .map(|name| BoundName {
                name,
                origin: origin.clone(),
                task_result: None,
                call_binding: None,
            })
            .collect();
        self.with_bound_names(bound_names, |body_scanner| {
            body_scanner.visit_block(&expr_for_loop.body);
        });
    }

    fn visit_expr_try(&mut self, expr_try: &'node syn::ExprTry) {
        let question_position = span::start_position(expr_try.question_token.span);
        if let Some(text) = expr_text::render_or_last_method(&expr_try.expr)
            .or_else(|| elided_scope_text(&expr_try.expr))
        {
            self.try_operand_texts.insert(question_position, text);
        }
        if !self.forwarded_sites.contains(&question_position) {
            self.classify_fallible(&expr_try.expr, Site::Try { question_position });
        }
        syn::visit::visit_expr_try(self, expr_try);
    }

    /// Classifies the returned value at [`Self::return_site`], unless it returns from a closure
    /// that declares a return type that isn't a `Result`, as [`NestedScope::declares_no_result`]
    /// tells.
    fn visit_expr_return(&mut self, expr_return: &'node syn::ExprReturn) {
        let returns_no_result = self.in_place_return_site.is_none()
            && self
                .nested_scopes
                .iter()
                .rev()
                .find(|nested_scope| {
                    matches!(
                        nested_scope.kind,
                        NestedScopeKind::Closure | NestedScopeKind::AsyncBlock
                    )
                })
                .is_some_and(|nested_scope| nested_scope.declares_no_result);
        if let Some(returned) = &expr_return.expr
            && !returns_no_result
        {
            self.classify_fallible(returned, self.return_site());
        }
        syn::visit::visit_expr_return(self, expr_return);
    }

    /// Visits each arm with the names that its pattern binds, as [`Self::arm_bound_names`] finds
    /// them, and with the callee that its `Err(binding)` pattern binds, if any.
    fn visit_expr_match(&mut self, expr_match: &'node syn::ExprMatch) {
        self.match_forwarding(expr_match);
        for attr in &expr_match.attrs {
            self.visit_attribute(attr);
        }
        self.visit_expr(&expr_match.expr);
        for (arm_index, arm) in expr_match.arms.iter().enumerate() {
            let bound_names = self.arm_bound_names(expr_match, arm_index);
            let err_bindings = self
                .err_binding_call(&arm.pat, &expr_match.expr)
                .into_iter()
                .collect();
            self.with_bound_names(bound_names, |body_scanner| {
                body_scanner.with_err_bindings(err_bindings, true, |body_scanner| {
                    body_scanner.visit_arm(arm);
                });
            });
        }
    }

    /// Visits the `then` branch with the callees that the `Err(binding)` patterns of the
    /// condition's `let` expressions bind.
    fn visit_expr_if(&mut self, expr_if: &'node syn::ExprIf) {
        self.if_let_forwarding(expr_if);
        for attr in &expr_if.attrs {
            self.visit_attribute(attr);
        }
        self.visit_expr(&expr_if.cond);
        let bound_names = self.let_condition_bound_names(&expr_if.cond);
        let err_bindings = self.if_let_err_bindings(expr_if);
        self.with_bound_names(bound_names, |body_scanner| {
            body_scanner.with_err_bindings(err_bindings, true, |body_scanner| {
                body_scanner.visit_block(&expr_if.then_branch);
            });
        });
        if let Some((_, else_branch)) = &expr_if.else_branch {
            self.visit_expr(else_branch);
        }
    }

    fn visit_expr_while(&mut self, expr_while: &'node syn::ExprWhile) {
        for attr in &expr_while.attrs {
            self.visit_attribute(attr);
        }
        if let Some(label) = &expr_while.label {
            self.visit_label(label);
        }
        self.visit_expr(&expr_while.cond);
        let bound_names = self.let_condition_bound_names(&expr_while.cond);
        self.with_bound_names(bound_names, |body_scanner| {
            body_scanner.visit_block(&expr_while.body);
        });
    }

    /// Records the path as a mention or a data mention, as [`Self::record_path_mention`] decides.
    fn visit_expr_path(&mut self, expr_path: &'node syn::ExprPath) {
        if let Some(path) = self.symbol(&expr_path.path) {
            self.record_path_mention(path, path_position(&expr_path.path));
        }
        syn::visit::visit_expr_path(self, expr_path);
    }

    /// Records a call of a `let` binding of a fn path, as [`Self::fn_path_binding_calls`] holds
    /// them, and the fn path as a nested callee, the callable parameters that a spawn call hands
    /// its task, as [`Self::record_spawned_params`] describes, and the data of a constructor call
    /// that isn't itself data of another constructor, as [`Self::record_constructor_data`]
    /// describes.
    fn visit_expr_call(&mut self, call: &'node syn::ExprCall) {
        if let Some((path, spellings)) = self.constructor_call(call)
            && !self.data_constructors.contains_key(&path_position(path))
        {
            self.record_constructor_args(spellings.primary(), &call.args, &mut Vec::new());
        }
        if let syn::Expr::Path(expr_path) = peel_parens(&call.func)
            && let Some(ident) = expr_path.path.get_ident()
            && let Some(fn_path_binding) = self.fn_path_bindings.get(&ident.to_string())
        {
            self.facts
                .nested_callees
                .insert(fn_path_binding.callee.clone());
            let position = span::start_position(ident.span());
            let fn_path_binding_call = FnPathBindingCall {
                position,
                name: ident.to_string(),
                path: fn_path_binding.text.clone(),
            };
            self.fn_path_binding_calls
                .entry(position)
                .or_insert(fn_path_binding_call);
        }
        if let Some(name) = call_path_last(call) {
            self.record_spawned_params(&name, &call.args);
        }
        syn::visit::visit_expr_call(self, call);
    }

    /// Records the method as a mention, what the call tells about the closures passed to it, and
    /// the callable parameters that a spawn call hands its task, as [`Self::record_spawned_params`]
    /// describes.
    fn visit_expr_method_call(&mut self, method_call: &'node syn::ExprMethodCall) {
        self.facts.mentions.insert(self.method_path(method_call));
        let method = method_call.method.to_string();
        self.record_spawned_params(&method, &method_call.args);
        for (arg_index, arg) in method_call.args.iter().enumerate() {
            if let syn::Expr::Closure(closure) = peel_references(arg) {
                let context = ClosureContext {
                    param_origin: self.closure_param_origin(method_call, arg_index),
                    returns_option: known_apis::OPTION_CLOSURE_METHODS.contains(&method.as_str()),
                    err_param_bindings: self.err_param_bindings(method_call, arg_index),
                };
                self.closure_contexts
                    .insert(closure_position(closure), context);
            }
        }
        syn::visit::visit_expr_method_call(self, method_call);
    }

    /// Records the data of the struct literal, unless it is itself data of another constructor, as
    /// [`Self::record_constructor_data`] describes, and its path as a mention or a data mention, as
    /// [`Self::record_path_mention`] decides.
    fn visit_expr_struct(&mut self, expr_struct: &'node syn::ExprStruct) {
        if let Some(spellings) = self.struct_literal_spellings(expr_struct) {
            let position = path_position(&expr_struct.path);
            if !self.data_constructors.contains_key(&position) {
                self.record_constructor_args(
                    spellings.primary(),
                    struct_literal_values(expr_struct),
                    &mut Vec::new(),
                );
            }
            self.record_path_mention(spellings.primary().clone(), position);
        }
        syn::visit::visit_expr_struct(self, expr_struct);
    }

    fn visit_macro(&mut self, mac: &'node syn::Macro) {
        let macro_kind = macros::kind(mac);
        if let Some(callee) = self.macro_callee(mac) {
            self.facts.mentions.extend(
                callee
                    .spellings
                    .paths()
                    .iter()
                    .map(|callee_path| callee_path.path.clone()),
            );
        }
        if macro_kind == MacroKind::Anyhow {
            self.facts.mentions.insert(SymbolPath::anyhow_error());
            let position = macro_position(mac);
            if !is_anyhow_constructor(mac) && !self.forwarded_sites.contains(&position) {
                self.record(
                    ObligationKind::Direct {
                        error: anyhow_error_spellings(),
                        mapping: Mapping::Unchanged,
                    },
                    position,
                    false,
                );
            }
        }
        let Some(macro_body) = macros::parse_body(mac, macro_kind) else {
            for ident in macros::identifiers(&mac.tokens) {
                self.facts
                    .mentions
                    .insert(SymbolPath::single(&ident.to_string()));
            }
            if macros::is_quasi_quote(mac) {
                return;
            }
            let name = expr_text::path_text(&mac.path);
            let record_unparsed_sites = |body_scanner: &mut Self| {
                for question_position in macros::try_operator_positions(&mac.tokens) {
                    let site = Site::Try { question_position };
                    let description = format!(
                        "a `?` in the unparsed arguments of `{name}!` forwards {UNTRACED_ORIGIN}"
                    );
                    body_scanner.record_opaque(question_position, site, false, description);
                }
            };
            if macro_kind == MacroKind::Generator {
                self.with_nested_scope(NestedScope::GENERATOR, record_unparsed_sites);
            } else {
                record_unparsed_sites(self);
            }
            return;
        };
        let visit_body = |body_scanner: &mut Self| {
            for expr in macro_body.exprs.iter().chain(&macro_body.arm_bodies) {
                body_scanner.visit_expr(expr);
            }
            body_scanner.visit_stmts(&macro_body.stmts);
        };
        if macro_kind == MacroKind::Generator {
            self.with_nested_scope(NestedScope::GENERATOR, visit_body);
        } else {
            visit_body(self);
        }
    }
}

/// Looks for a plain path with a given name.
///
/// # Type Parameters
///
/// * `'name` - The lifetime of the name looked for.
struct IdentFinder<'name> {
    name: &'name str,
    is_found: bool,
}

impl<'node> Visit<'node> for IdentFinder<'_> {
    fn visit_expr_path(&mut self, expr_path: &'node syn::ExprPath) {
        self.is_found |= expr_path.qself.is_none() && expr_path.path.is_ident(self.name);
    }
}

/// Collects the assignments of a statement, in order, outside nested items.
///
/// # Type Parameters
///
/// * `'node` - The lifetime of the syntax tree the statement is in.
struct AssignmentCollector<'node> {
    assignments: Vec<&'node syn::ExprAssign>,
}

impl<'node> Visit<'node> for AssignmentCollector<'node> {
    fn visit_item(&mut self, _item: &'node syn::Item) {}

    fn visit_expr_assign(&mut self, expr_assign: &'node syn::ExprAssign) {
        self.assignments.push(expr_assign);
        syn::visit::visit_expr_assign(self, expr_assign);
    }
}

/// Looks for the places where the value of a binding leaves its scope, outside nested scopes. A
/// later binding of the name hides the binding: the statements after a `let` that binds it again,
/// and the `if let` and `while let` bodies, `for` bodies and `match` arms whose patterns bind it,
/// are skipped. A `let` that passes the binding on, such as `let r = r.context(..);`, continues it
/// instead.
///
/// # Type Parameters
///
/// * `'name` - The lifetime of the binding's name.
struct BindingExitFinder<'name> {
    name: &'name str,

    /// The position of the first `?` on the binding, under the adaptors that
    /// [`peel_forwarding_adaptors`] peels.
    question_position: Option<Position>,

    /// The rendering of the operand of that `?`, as written.
    question_operand_text: Option<String>,

    /// Whether a `return` returns the binding, also under the adaptors that
    /// [`peel_forwarding_adaptors`] peels.
    is_returned: bool,

    /// Whether that `?` or a `return` of the binding is under `.context(..)` or
    /// `.with_context(..)`, as [`has_context_adaptor`] decides.
    is_context_mapped: bool,

    /// Whether that `?`, a `return` of the binding or a `let` that passes it on awaits it, as
    /// [`awaits_forwarded`] decides.
    is_awaited: bool,
}

impl BindingExitFinder<'_> {
    /// Visits `stmts` up to a `let` statement that binds the name again, whose initializer and
    /// `else` block are still visited. A `let` that passes the binding on, as [`passes_binding_on`]
    /// decides, continues the binding instead, and the visit goes on past it.
    ///
    /// # Returns
    ///
    /// Whether a `let` statement of `stmts` binds the name again, other than one that passes the
    /// binding on.
    fn visit_stmts_until_rebound(&mut self, stmts: &[syn::Stmt]) -> bool {
        for stmt in stmts {
            if let syn::Stmt::Local(local) = stmt
                && self.binds_name(&local.pat)
            {
                let Some(local_init) = &local.init else {
                    return true;
                };
                self.visit_local_init(local_init);
                if !passes_binding_on(local, self.name) {
                    return true;
                }
                self.is_context_mapped |= has_context_adaptor(&local_init.expr);
                self.is_awaited |= awaits_forwarded(&local_init.expr);
                continue;
            }
            self.visit_stmt(stmt);
        }
        false
    }

    /// # Returns
    ///
    /// Whether `pat` binds the name.
    fn binds_name(&self, pat: &syn::Pat) -> bool {
        patterns::idents(pat).iter().any(|ident| ident == self.name)
    }

    /// # Returns
    ///
    /// Whether a `let` of the condition `cond` of an `if` or a `while` binds the name.
    fn condition_binds_name(&self, cond: &syn::Expr) -> bool {
        patterns::let_condition_patterns(cond)
            .into_iter()
            .any(|pat| self.binds_name(pat))
    }
}

impl<'node> Visit<'node> for BindingExitFinder<'_> {
    fn visit_block(&mut self, block: &'node syn::Block) {
        self.visit_stmts_until_rebound(&block.stmts);
    }

    fn visit_expr_if(&mut self, expr_if: &'node syn::ExprIf) {
        self.visit_expr(&expr_if.cond);
        if !self.condition_binds_name(&expr_if.cond) {
            self.visit_block(&expr_if.then_branch);
        }
        if let Some((_, else_branch)) = &expr_if.else_branch {
            self.visit_expr(else_branch);
        }
    }

    fn visit_expr_while(&mut self, expr_while: &'node syn::ExprWhile) {
        self.visit_expr(&expr_while.cond);
        if !self.condition_binds_name(&expr_while.cond) {
            self.visit_block(&expr_while.body);
        }
    }

    fn visit_expr_for_loop(&mut self, expr_for_loop: &'node syn::ExprForLoop) {
        self.visit_expr(&expr_for_loop.expr);
        if !self.binds_name(&expr_for_loop.pat) {
            self.visit_block(&expr_for_loop.body);
        }
    }

    fn visit_arm(&mut self, arm: &'node syn::Arm) {
        if !self.binds_name(&arm.pat) {
            syn::visit::visit_arm(self, arm);
        }
    }

    fn visit_expr_closure(&mut self, _closure: &'node syn::ExprClosure) {}

    fn visit_expr_async(&mut self, _expr_async: &'node syn::ExprAsync) {}

    fn visit_expr_try_block(&mut self, _expr_try_block: &'node syn::ExprTryBlock) {}

    fn visit_item(&mut self, _item: &'node syn::Item) {}

    fn visit_expr_try(&mut self, expr_try: &'node syn::ExprTry) {
        if self.question_position.is_none()
            && is_ident_path(peel_forwarding_adaptors(&expr_try.expr), self.name)
        {
            self.question_position = Some(span::start_position(expr_try.question_token.span));
            self.question_operand_text = expr_text::render_or_last_method(&expr_try.expr);
            self.is_context_mapped |= has_context_adaptor(&expr_try.expr);
            self.is_awaited |= awaits_forwarded(&expr_try.expr);
        }
        syn::visit::visit_expr_try(self, expr_try);
    }

    fn visit_expr_return(&mut self, expr_return: &'node syn::ExprReturn) {
        if let Some(returned) = &expr_return.expr
            && is_ident_path(peel_forwarding_adaptors(returned), self.name)
        {
            self.is_returned = true;
            self.is_context_mapped |= has_context_adaptor(returned);
            self.is_awaited |= awaits_forwarded(returned);
        }
        syn::visit::visit_expr_return(self, expr_return);
    }
}

/// # Returns
///
/// ``"mapped into [`X`]"`` for each target that a mapper maps errors into, as [`mapped_primaries`]
/// names them.
fn mapped_ways(errors: &[Spellings]) -> Vec<String> {
    mapped_primaries(errors)
        .into_iter()
        .map(|primary| format!("mapped into [`{primary}`]"))
        .collect()
}

/// # Returns
///
/// Whether `local` binds `name` again to the value of the earlier binding of `name`, passed on
/// under the adaptors that [`peel_forwarding_adaptors`] peels, such as `let r = r.context(..);`.
fn passes_binding_on(local: &syn::Local, name: &str) -> bool {
    matches!(peel_pat_type(&local.pat), syn::Pat::Ident(pat_ident) if pat_ident.ident == name)
        && local.init.as_ref().is_some_and(|local_init| {
            local_init.diverge.is_none()
                && is_ident_path(peel_forwarding_adaptors(&local_init.expr), name)
        })
}

/// # Returns
///
/// `expr` without parentheses and invisible groups.
fn peel_parens(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match expr {
            syn::Expr::Paren(expr_paren) => &expr_paren.expr,
            syn::Expr::Group(expr_group) => &expr_group.expr,
            _ => return expr,
        };
    }
}

/// # Returns
///
/// `expr` without parentheses, invisible groups and `.await`.
fn peel_await_and_parens(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match peel_parens(expr) {
            syn::Expr::Await(expr_await) => &expr_await.base,
            peeled => return peeled,
        };
    }
}

/// # Returns
///
/// `expr` without `.await`, parentheses and the error adaptors that [`is_error_adaptor_call`]
/// matches, such as `.map(..)` and `.context(..)`.
fn peel_error_adaptors(expr: &syn::Expr) -> &syn::Expr {
    peel_awaited_error_adaptors(expr).expr
}

/// # Returns
///
/// Whether the scrutinee `scrutinee` of a `match`, `if let` or `let`-`else` awaits the future it
/// matches on, after peeling references and the error adaptors that [`peel_awaited_error_adaptors`]
/// peels, such as `f.await` or `&f.await`.
fn is_awaited_scrutinee(scrutinee: &syn::Expr) -> bool {
    peel_awaited_error_adaptors(peel_references(scrutinee)).is_awaited
}

/// # Returns
///
/// `expr` without `.await`, parentheses and the error adaptors, as [`peel_error_adaptors`] peels
/// them, with whether a `.await` is peeled.
fn peel_awaited_error_adaptors(mut expr: &syn::Expr) -> PeeledErrorAdaptors<'_> {
    let mut is_awaited = false;
    loop {
        expr = match peel_parens(expr) {
            syn::Expr::Await(expr_await) => {
                is_awaited = true;
                &expr_await.base
            }
            syn::Expr::MethodCall(method_call) if is_error_adaptor_call(method_call) => {
                &method_call.receiver
            }
            peeled => {
                return PeeledErrorAdaptors {
                    expr: peeled,
                    is_awaited,
                };
            }
        };
    }
}

/// # Returns
///
/// `expr` without `.await`, parentheses and the error adaptors that [`is_error_adaptor_call`]
/// matches other than `.map_err(..)`: those that pass the receiver's error on, such as `.map(..)`,
/// or add context to it, such as `.context(..)`.
fn peel_forwarding_adaptors(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match peel_await_and_parens(expr) {
            syn::Expr::MethodCall(method_call)
                if method_call.method != "map_err" && is_error_adaptor_call(method_call) =>
            {
                &method_call.receiver
            }
            peeled => return peeled,
        };
    }
}

/// # Returns
///
/// Whether `expr` passes its receiver on under `.context(..)` or `.with_context(..)`, among the
/// adaptors that [`peel_forwarding_adaptors`] peels.
fn has_context_adaptor(mut expr: &syn::Expr) -> bool {
    loop {
        expr = match peel_await_and_parens(expr) {
            syn::Expr::MethodCall(method_call) if is_context_call(method_call) => {
                return true;
            }
            syn::Expr::MethodCall(method_call)
                if method_call.method != "map_err" && is_error_adaptor_call(method_call) =>
            {
                &method_call.receiver
            }
            _ => return false,
        };
    }
}

/// # Returns
///
/// Whether `expr` awaits its receiver under the adaptors that [`peel_forwarding_adaptors`] peels,
/// such as the `.await` of `f.await.context(..)`.
fn awaits_forwarded(mut expr: &syn::Expr) -> bool {
    loop {
        expr = match peel_parens(expr) {
            syn::Expr::Await(_) => return true,
            syn::Expr::MethodCall(method_call)
                if method_call.method != "map_err" && is_error_adaptor_call(method_call) =>
            {
                &method_call.receiver
            }
            _ => return false,
        };
    }
}

/// # Returns
///
/// The expression at the root of a method chain: `expr` without `.await`, parentheses, method calls
/// and the future wrappers that [`future_wrapper_operand`] matches, in any order, so
/// `Box::pin(timeout(d, f)).await.map_err(g)` gives `timeout(d, f)`. The root is owned if a wrapper
/// is a macro.
fn chain_root(mut expr: &syn::Expr) -> Cow<'_, syn::Expr> {
    while let syn::Expr::MethodCall(method_call) = peel_await_and_parens(expr) {
        expr = &method_call.receiver;
    }
    let root = peel_await_and_parens(expr);
    match future_wrapper_operand(root) {
        Some(Cow::Borrowed(operand)) => chain_root(operand),
        Some(Cow::Owned(operand)) => Cow::Owned(chain_root(&operand).into_owned()),
        None => Cow::Borrowed(root),
    }
}

/// # Returns
///
/// `expr` without parentheses, `.await`, `.into()`, `Into::into(x)`, `X::from(x)` and
/// `Box::new(x)`.
fn peel_conversions(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        let peeled = peel_await_and_parens(expr);
        match conversion_operand(peeled) {
            Some(operand) => expr = operand,
            None => return peeled,
        }
    }
}

/// # Returns
///
/// `expr` without the conversions that [`peel_conversions`] peels and argument-less `.clone()`
/// calls.
fn peel_clones(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match peel_conversions(expr) {
            syn::Expr::MethodCall(method_call)
                if method_call.method == "clone" && method_call.args.is_empty() =>
            {
                &method_call.receiver
            }
            peeled => return peeled,
        };
    }
}

/// # Returns
///
/// `expr` without parentheses and without the blocks around a tail expression.
fn peel_block_tail(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match peel_parens(expr) {
            syn::Expr::Block(expr_block) => match blocks::tail(&expr_block.block) {
                Some(tail) => tail,
                None => return expr,
            },
            peeled => return peeled,
        };
    }
}

/// # Returns
///
/// Whether `expr` never produces a value: a `return`, `break` or `continue`, a `panic!`-like or
/// `bail!` macro, or a block that ends with one.
fn is_diverging(expr: &syn::Expr) -> bool {
    let is_diverging_macro = |mac: &syn::Macro| {
        macros::kind(mac) == MacroKind::Diverging
            || mac
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "bail")
    };
    match peel_parens(expr) {
        syn::Expr::Return(_) | syn::Expr::Break(_) | syn::Expr::Continue(_) => true,
        syn::Expr::Macro(expr_macro) => is_diverging_macro(&expr_macro.mac),
        syn::Expr::Block(expr_block) => match expr_block.block.stmts.last() {
            Some(syn::Stmt::Expr(last, _)) => is_diverging(last),
            Some(syn::Stmt::Macro(stmt_macro)) => is_diverging_macro(&stmt_macro.mac),
            _ => false,
        },
        _ => false,
    }
}

/// # Returns
///
/// Whether `expr`, after peeling parentheses, is an operator expression: a binary one, such as
/// `a + b`, or a negation, `-a` or `!a`, of anything but a literal.
fn is_operator_expr(expr: &syn::Expr) -> bool {
    match peel_parens(expr) {
        syn::Expr::Binary(_) => true,
        syn::Expr::Unary(expr_unary) => {
            matches!(expr_unary.op, syn::UnOp::Neg(_) | syn::UnOp::Not(_))
                && !matches!(peel_parens(&expr_unary.expr), syn::Expr::Lit(_))
        }
        _ => false,
    }
}

/// # Returns
///
/// Whether `expr` is always an `Ok(..)`, so it carries no error: an `Ok(..)` call, a block or an
/// `unsafe` block whose tail is always one, or an `if` with an `else` or a `match` whose every
/// branch is always one or diverges, as [`is_diverging`] decides, with at least one that is.
fn is_always_ok(expr: &syn::Expr) -> bool {
    let is_ok_or_diverging = |branch: &syn::Expr| is_always_ok(branch) || is_diverging(branch);
    let has_ok = |branches: &[&syn::Expr]| branches.iter().any(|branch| is_always_ok(branch));
    match peel_parens(expr) {
        syn::Expr::Call(call) => is_constructor_path(&call.func, "Ok"),
        syn::Expr::Block(expr_block) if expr_block.label.is_none() => {
            blocks::tail(&expr_block.block).is_some_and(is_always_ok)
        }
        syn::Expr::Unsafe(expr_unsafe) => {
            blocks::tail(&expr_unsafe.block).is_some_and(is_always_ok)
        }
        syn::Expr::If(expr_if) => {
            let Some((_, else_branch)) = &expr_if.else_branch else {
                return false;
            };
            let Some(then_value) = blocks::tail(&expr_if.then_branch) else {
                return false;
            };
            let branches = [then_value, &**else_branch];
            branches.iter().all(|branch| is_ok_or_diverging(branch)) && has_ok(&branches)
        }
        syn::Expr::Match(expr_match) => {
            let branches: Vec<&syn::Expr> = expr_match.arms.iter().map(|arm| &*arm.body).collect();
            branches.iter().all(|branch| is_ok_or_diverging(branch)) && has_ok(&branches)
        }
        _ => false,
    }
}

/// # Returns
///
/// Whether `local` binds a name that can't be assigned again, as [`is_immutable_ident`] decides, to
/// a block without a label or an `unsafe` block, after peeling parentheses, without an `else`.
fn binds_plain_block(local: &syn::Local) -> bool {
    let is_plain_block = local.init.as_ref().is_some_and(|local_init| {
        local_init.diverge.is_none()
            && match peel_parens(&local_init.expr) {
                syn::Expr::Block(expr_block) => expr_block.label.is_none(),
                syn::Expr::Unsafe(_) => true,
                _ => false,
            }
    });
    is_plain_block && is_immutable_ident(&local.pat)
}

/// # Returns
///
/// Whether `pat` binds a single name that can't be assigned again, as `name` or `name: T` without
/// `mut`, `ref` or a subpattern.
fn is_immutable_ident(pat: &syn::Pat) -> bool {
    matches!(
        peel_pat_type(pat),
        syn::Pat::Ident(pat_ident)
            if pat_ident.mutability.is_none()
                && pat_ident.by_ref.is_none()
                && pat_ident.subpat.is_none()
    )
}

/// # Returns
///
/// Whether `expr` calls a sink, such as `.collect()` or `try_join_all(..)`, under error adaptors.
fn is_sink_call(expr: &syn::Expr) -> bool {
    match peel_error_adaptors(expr) {
        syn::Expr::MethodCall(method_call) => {
            known_apis::SINK_METHODS.contains(&method_call.method.to_string().as_str())
        }
        syn::Expr::Call(call) => {
            call_path_last(call).is_some_and(|last| known_apis::SINK_FNS.contains(&last.as_str()))
        }
        _ => false,
    }
}

/// # Returns
///
/// Whether `method_call` passes its receiver's error to the callable it takes at `arg_index`, as
/// `.or_else(f)` and the first callable of `.map_or_else(f, g)` do.
fn passes_receiver_error(method_call: &syn::ExprMethodCall, arg_index: usize) -> bool {
    arg_index == 0
        && matches!(
            method_call.method.to_string().as_str(),
            "or_else" | "map_or_else"
        )
}

/// # Returns
///
/// The names that the `let` statements of `expr` bind, if it is a block, or nothing otherwise.
fn let_bound_names(expr: &syn::Expr) -> Vec<String> {
    let syn::Expr::Block(expr_block) = peel_parens(expr) else {
        return Vec::new();
    };
    expr_block
        .block
        .stmts
        .iter()
        .filter_map(|stmt| match stmt {
            syn::Stmt::Local(local) => Some(patterns::idents(&local.pat)),
            _ => None,
        })
        .flatten()
        .collect()
}

/// # Returns
///
/// The expression whose value a closure returns: its body's tail, or the tail of an `async` block
/// that its body is, also behind the future wrappers that [`passed_async_block`] peels.
fn closure_result(closure: &syn::ExprClosure) -> &syn::Expr {
    let value = peel_block_tail(&closure.body);
    passed_async_block(value)
        .and_then(|expr_async| blocks::tail(&expr_async.block))
        .map_or(value, peel_block_tail)
}

/// # Returns
///
/// The method names of the receiver chain `expr`, innermost last, without the call at its root.
fn chain_methods(mut expr: &syn::Expr) -> Vec<SymbolPath> {
    let mut chain_methods = Vec::new();
    while let syn::Expr::MethodCall(method_call) = peel_await_and_parens(expr) {
        chain_methods.push(SymbolPath::single(&method_call.method.to_string()));
        expr = &method_call.receiver;
    }
    chain_methods
}

/// # Returns
///
/// `expr` without parentheses, invisible groups and `&` or `&mut` references.
fn peel_references(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match peel_parens(expr) {
            syn::Expr::Reference(expr_reference) => &expr_reference.expr,
            peeled => return peeled,
        };
    }
}

/// # Returns
///
/// The future that `expr` wraps, after peeling parentheses, if `expr` is a future wrapper:
///
/// * The only argument of a call of a fn that [`known_apis::FUTURE_WRAPPER_FNS`] lists, such as
///   `Box::pin(x)`.
/// * The receiver of a call with at most one argument of a method that
///   [`known_apis::FUTURE_WRAPPER_METHODS`] lists, such as `x.boxed()`.
/// * The only expression of a macro that [`known_apis::FUTURE_WRAPPER_MACROS`] lists, such as
///   `std::pin::pin!(x)`, parsed from the macro's tokens and so owned.
///
/// It is [`None`] if `expr` is none of these.
fn future_wrapper_operand(expr: &syn::Expr) -> Option<Cow<'_, syn::Expr>> {
    match peel_parens(expr) {
        syn::Expr::Call(call)
            if known_apis::FUTURE_WRAPPER_FNS
                .iter()
                .any(|(qualifier, name)| is_path_named(&call.func, qualifier, name)) =>
        {
            only_argument(&call.args).map(Cow::Borrowed)
        }
        syn::Expr::MethodCall(method_call) if is_future_wrapper_method_call(expr) => {
            Some(Cow::Borrowed(&*method_call.receiver))
        }
        syn::Expr::Macro(expr_macro)
            if expr_macro.mac.path.segments.last().is_some_and(|segment| {
                known_apis::FUTURE_WRAPPER_MACROS.contains(&segment.ident.to_string().as_str())
            }) =>
        {
            let macro_body = macros::parse_body(&expr_macro.mac, MacroKind::Other)?;
            let mut exprs = macro_body.exprs.into_iter();
            match (exprs.next(), exprs.next()) {
                (Some(operand), None) => Some(Cow::Owned(operand)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// # Returns
///
/// Whether `expr`, after peeling parentheses, is a call with at most one argument of a method that
/// [`known_apis::FUTURE_WRAPPER_METHODS`] lists, such as `x.boxed()`, on a receiver other than
/// `self`, whose same-named method is taken as the fn's own method, such as `self.instrument(job)`.
/// A same-named method that isn't a future wrapper may be called on any receiver too, so such a
/// call is taken as a wrapper only where its value is a future that the fn runs, such as an awaited
/// one.
fn is_future_wrapper_method_call(expr: &syn::Expr) -> bool {
    matches!(
        peel_parens(expr),
        syn::Expr::MethodCall(method_call)
            if method_call.args.len() <= 1
                && !is_ident_path(peel_parens(&method_call.receiver), "self")
                && known_apis::FUTURE_WRAPPER_METHODS
                    .contains(&method_call.method.to_string().as_str())
    )
}

/// # Returns
///
/// `expr` without parentheses and the future wrappers around it, as [`future_wrapper_operand`]
/// matches them, nested in any order. The future is owned if a wrapper is a macro.
fn peel_future_wrappers(expr: &syn::Expr) -> Cow<'_, syn::Expr> {
    match future_wrapper_operand(expr) {
        Some(Cow::Borrowed(operand)) => peel_future_wrappers(operand),
        Some(Cow::Owned(operand)) => Cow::Owned(peel_future_wrappers(&operand).into_owned()),
        None => Cow::Borrowed(peel_parens(expr)),
    }
}

/// # Returns
///
/// `future` without the future wrappers that [`peel_future_wrappers`] peels, owned if `future` is.
fn peel_owned_future_wrappers(future: Cow<'_, syn::Expr>) -> Cow<'_, syn::Expr> {
    match future {
        Cow::Borrowed(future) => peel_future_wrappers(future),
        Cow::Owned(future) => Cow::Owned(peel_future_wrappers(&future).into_owned()),
    }
}

/// # Returns
///
/// The future `x` that `expr` runs under a timeout, `timeout(_, x)` or `timeout_at(_, x)`, after
/// peeling parentheses, `.await`, the future wrappers that [`future_wrapper_operand`] matches and
/// the error adaptors that keep the timeout's `Ok` value, `.map_err(..)`, `.inspect(..)`,
/// `.inspect_err(..)` and the context adaptors that [`is_context_call`] matches, and after stepping
/// into the future of `block_on(..)`, its last argument, or of `recv.block_on(..)`, its only one.
/// The future is owned if a wrapper is a macro, and [`None`] if `expr` runs no timeout so.
fn timed_out_future(expr: &syn::Expr) -> Option<Cow<'_, syn::Expr>> {
    let peeled = peel_await_and_parens(expr);
    if let Some(operand) = future_wrapper_operand(peeled) {
        return match operand {
            Cow::Borrowed(operand) => timed_out_future(operand),
            Cow::Owned(operand) => {
                timed_out_future(&operand).map(|future| Cow::Owned(future.into_owned()))
            }
        };
    }
    match peeled {
        syn::Expr::MethodCall(method_call)
            if is_context_call(method_call)
                || matches!(
                    method_call.method.to_string().as_str(),
                    "map_err" | "inspect" | "inspect_err"
                ) =>
        {
            timed_out_future(&method_call.receiver)
        }
        syn::Expr::MethodCall(method_call) if method_call.method == "block_on" => {
            timed_out_future(only_argument(&method_call.args)?)
        }
        syn::Expr::Call(call) => match call_path_last(call)?.as_str() {
            "timeout" | "timeout_at" => call.args.iter().nth(1).map(Cow::Borrowed),
            "block_on" => timed_out_future(call.args.last()?),
            _ => None,
        },
        _ => None,
    }
}

/// # Returns
///
/// The future that the future wrappers of `expr` wrap, as [`peel_future_wrappers`] finds it, or
/// [`None`] if:
///
/// * `expr` is no future wrapper, as [`future_wrapper_operand`] matches it.
/// * `is_future` isn't set, so `expr` isn't known to be a future that the fn runs, and `expr` is a
///   call of a wrapper method, as [`is_future_wrapper_method_call`] matches it.
/// * The wrapped future is a closure or an async block of the body, which a call that it is passed
///   to or a task that runs it unwraps instead.
fn wrapped_future(expr: &syn::Expr, is_future: bool) -> Option<Cow<'_, syn::Expr>> {
    future_wrapper_operand(expr)?;
    if !is_future && is_future_wrapper_method_call(expr) {
        return None;
    }
    let wrapped = peel_future_wrappers(expr);
    let is_body_scope = matches!(
        wrapped,
        Cow::Borrowed(syn::Expr::Closure(_) | syn::Expr::Async(_))
    );
    (!is_body_scope).then_some(wrapped)
}

/// # Returns
///
/// The only argument of `args`, or [`None`] if there are none or several.
fn only_argument(
    args: &syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
) -> Option<&syn::Expr> {
    let mut args = args.iter();
    match (args.next(), args.next()) {
        (Some(arg), None) => Some(arg),
        _ => None,
    }
}

/// # Returns
///
/// Whether `method` returns a value taken from its receiver or its arguments, such as `.expect(..)`
/// or `.map_or(..)`, instead of a callee's result.
fn is_value_method(method: &str) -> bool {
    known_apis::RECEIVER_VALUE_METHODS.contains(&method)
        || known_apis::ARGUMENT_VALUE_METHODS.contains(&method)
}

/// # Returns
///
/// Whether `method_call` passes its receiver's error on, as `.map(..)` does, or maps it, as
/// `.map_err(..)` and the context adaptors that [`is_context_call`] matches do.
fn is_error_adaptor_call(method_call: &syn::ExprMethodCall) -> bool {
    is_error_adaptor_method(&method_call.method.to_string(), method_call.args.len())
}

/// # Returns
///
/// Whether a call of the method `method` with `arg_count` arguments is an error adaptor, as
/// [`is_error_adaptor_call`] decides.
fn is_error_adaptor_method(method: &str, arg_count: usize) -> bool {
    method == "map_err"
        || known_apis::PASS_THROUGH_METHODS.contains(&method)
        || is_context_adaptor(method, arg_count)
}

/// # Returns
///
/// The async block that `expr`, the body of a closure, evaluates to, after peeling parentheses, the
/// blocks around a tail and the future wrappers that [`future_wrapper_operand`] matches, or
/// [`None`] if it is none or if it is inside a macro's arguments, such as those of `pin!(..)`.
fn passed_async_block(expr: &syn::Expr) -> Option<&syn::ExprAsync> {
    let peeled = peel_block_tail(expr);
    if let syn::Expr::Async(expr_async) = peeled {
        return Some(expr_async);
    }
    match future_wrapper_operand(peeled)? {
        Cow::Borrowed(operand) => passed_async_block(operand),
        Cow::Owned(_) => None,
    }
}

/// # Returns
///
/// Whether `func` is a path whose last two segments are `qualifier` and `name`, such as `Box::pin`.
fn is_path_named(func: &syn::Expr, qualifier: &str, name: &str) -> bool {
    let syn::Expr::Path(expr_path) = peel_parens(func) else {
        return false;
    };
    let mut segments = expr_path.path.segments.iter().rev();
    segments.next().is_some_and(|segment| segment.ident == name)
        && segments
            .next()
            .is_some_and(|segment| segment.ident == qualifier)
}

/// # Returns
///
/// The position of the closure or the async block that the argument `arg` of a call passes, which
/// identifies it in [`BodyScanner::scope_index`], after peeling references and, around a closure,
/// the future wrappers that [`peel_borrowed_future_wrappers`] peels or, around an async block,
/// those that [`passed_async_block`] peels, or [`None`] if `arg` is neither.
fn passed_scope_position(arg: &syn::Expr) -> Option<Position> {
    let arg = peel_references(arg);
    if let syn::Expr::Closure(closure) = peel_borrowed_future_wrappers(arg) {
        return Some(closure_position(closure));
    }
    passed_async_block(arg).map(async_position)
}

/// # Returns
///
/// `expr` without parentheses and the future wrappers around it that [`future_wrapper_operand`]
/// matches, up to the first macro, whose operand isn't part of the body, so that the result borrows
/// from `expr`.
fn peel_borrowed_future_wrappers(expr: &syn::Expr) -> &syn::Expr {
    match future_wrapper_operand(expr) {
        Some(Cow::Borrowed(operand)) => peel_borrowed_future_wrappers(operand),
        _ => peel_parens(expr),
    }
}

/// # Returns
///
/// The position of `expr_async`'s `async`, which identifies it.
fn async_position(expr_async: &syn::ExprAsync) -> Position {
    span::start_position(expr_async.async_token.span)
}

/// Decides whether the callee named `name`, a method if `is_method` is set, runs the closures and
/// async blocks passed to it as part of its result, so that they are part of the fn when its error
/// leaves the fn. These don't:
///
/// * The adaptors and sinks that the scan classifies by rules of their own, such as `.map(f)`,
///   `.and_then(f)`, `.map_err(f)`, `.collect()` and `try_join_all(..)`, and methods whose closures
///   see an `Ok` value, such as `.map_ok(f)`.
/// * The fns with a rule of their own, such as `timeout(..)` and `block_on(..)`. A closure that
///   runs in place, such as the one of `std::thread::scope(|_| ..)`, is classified before.
/// * A spawn fn with one argument, which spawns a task, as [`spawn_task_arg`] traces it, and the
///   fns that run a closure elsewhere, such as `spawn_scoped(..)`.
///
/// # Returns
///
/// Whether the callee runs its passed scopes.
fn runs_passed_scopes(name: &str, is_method: bool, arg_count: usize) -> bool {
    let is_spawn = (known_apis::SPAWN_FNS.contains(&name) && arg_count == 1)
        || known_apis::RUN_ELSEWHERE_FNS.contains(&name);
    let has_own_rule =
        known_apis::OWN_RULE_FNS.contains(&name) || known_apis::SINK_FNS.contains(&name);
    let is_closure_adaptor = is_method
        && (known_apis::ITEM_METHODS.contains(&name)
            || known_apis::CLOSURE_ADAPTOR_METHODS.contains(&name)
            || known_apis::SINK_METHODS.contains(&name)
            || is_value_method(name)
            || is_error_adaptor_method(name, arg_count));
    !is_spawn && !has_own_rule && !is_closure_adaptor
}

/// # Returns
///
/// The only argument of `expr` if it is a call of a spawn fn or method that
/// [`known_apis::SPAWN_FNS`] lists with exactly one argument, such as the `run()` of
/// `tokio::spawn(run())` or the closure of `scope.spawn(|| ..)`, after peeling parentheses, or
/// [`None`] otherwise.
fn spawn_task_arg(expr: &syn::Expr) -> Option<&syn::Expr> {
    let (name, args) = match peel_parens(expr) {
        syn::Expr::Call(call) => (call_path_last(call)?, &call.args),
        syn::Expr::MethodCall(method_call) => (method_call.method.to_string(), &method_call.args),
        _ => return None,
    };
    if !known_apis::SPAWN_FNS.contains(&name.as_str()) {
        return None;
    }
    only_argument(args)
}

/// # Returns
///
/// `expr` without parentheses and the error adaptors that [`is_error_adaptor_call`] matches, such
/// as `.map_err(..)` and `.context(..)`, but with a final `.await` kept, so that
/// `handle.await.map_err(f)` gives `handle.await`.
fn peel_join_adaptors(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match peel_parens(expr) {
            syn::Expr::MethodCall(method_call) if is_error_adaptor_call(method_call) => {
                &method_call.receiver
            }
            peeled => return peeled,
        };
    }
}

/// # Returns
///
/// Whether `expr` is an awaited `spawn(..)` or `spawn_blocking(..)` call or method call, directly
/// or as the value of a closure that runs in place, such as `(|| tokio::spawn(..))().await`, also
/// behind future wrappers, as [`peel_future_wrappers`] peels them.
fn is_awaited_spawn(expr: &syn::Expr) -> bool {
    let syn::Expr::Await(expr_await) = peel_parens(expr) else {
        return false;
    };
    let unwrapped = peel_future_wrappers(&expr_await.base);
    let mut awaited: &syn::Expr = &unwrapped;
    while let syn::Expr::Call(call) = peel_parens(awaited)
        && let Some(closure) = in_place_closure(call)
    {
        awaited = peel_block_tail(&closure.body);
    }
    is_spawn_call(awaited)
}

/// # Returns
///
/// Whether `expr` is a `spawn(..)` or `spawn_blocking(..)` call or method call.
fn is_spawn_call(expr: &syn::Expr) -> bool {
    match peel_parens(expr) {
        syn::Expr::Call(call) => {
            call_path_last(call).is_some_and(|last| known_apis::SPAWN_FNS.contains(&last.as_str()))
        }
        syn::Expr::MethodCall(method_call) => {
            known_apis::SPAWN_FNS.contains(&method_call.method.to_string().as_str())
        }
        _ => false,
    }
}

/// # Returns
///
/// The closure that `call` runs in place and whose value is the call's value, or [`None`] if there
/// is none, or if it is async or its body is an async block. A closure runs in place when it is
/// called on the spot, such as `(|| body)()`, or is the only argument of a fn that
/// [`known_apis::IN_PLACE_FNS`] lists.
fn in_place_closure(call: &syn::ExprCall) -> Option<&syn::ExprClosure> {
    let closure = match peel_parens(&call.func) {
        syn::Expr::Closure(closure) => closure,
        _ if call_path_last(call)
            .is_some_and(|last| known_apis::IN_PLACE_FNS.contains(&last.as_str())) =>
        {
            match peel_parens(only_argument(&call.args)?) {
                syn::Expr::Closure(closure) => closure,
                _ => return None,
            }
        }
        _ => return None,
    };
    (!is_async_closure(closure)).then_some(closure)
}

/// # Returns
///
/// Whether `closure` is async or its body is an async block, also behind the future wrappers that
/// [`passed_async_block`] peels, so that calling it doesn't run its body.
fn is_async_closure(closure: &syn::ExprClosure) -> bool {
    closure.asyncness.is_some() || passed_async_block(&closure.body).is_some()
}

/// # Returns
///
/// The converted operand `x` if `expr` is `x.into()`, `Into::into(x)`, `X::from(x)` or
/// `Box::new(x)`, or [`None`] otherwise.
fn conversion_operand(expr: &syn::Expr) -> Option<&syn::Expr> {
    match expr {
        syn::Expr::MethodCall(method_call)
            if method_call.method == "into" && method_call.args.is_empty() =>
        {
            Some(&method_call.receiver)
        }
        syn::Expr::Call(call) => conversion_call_operand(call),
        _ => None,
    }
}

/// # Returns
///
/// The converted operand `x` if `call` is `Into::into(x)`, `X::from(x)` or `Box::new(x)`, or
/// [`None`] otherwise.
fn conversion_call_operand(call: &syn::ExprCall) -> Option<&syn::Expr> {
    if !is_conversion_fn(&call.func) {
        return None;
    }
    only_argument(&call.args)
}

/// # Returns
///
/// Whether `expr` is `x.into()`, `Into::into(x)`, `X::from(x)` or `Box::new(x)`.
fn is_conversion(expr: &syn::Expr) -> bool {
    conversion_operand(peel_parens(expr)).is_some()
}

/// # Returns
///
/// Whether `func` is `Into::into`, `X::from` or `Box::new`.
fn is_conversion_fn(func: &syn::Expr) -> bool {
    let syn::Expr::Path(expr_path) = peel_parens(func) else {
        return false;
    };
    let segments: Vec<String> = expr_path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    match segments.as_slice() {
        [.., qualifier, last] => {
            (qualifier == "Into" && last == "into")
                || last == "from"
                || (qualifier == "Box" && last == "new")
        }
        _ => false,
    }
}

/// # Returns
///
/// Whether `expr` is `name`, `name.into()`, `X::from(name)` or `Into::into(name)`.
fn is_conversion_of(expr: &syn::Expr, name: &str) -> bool {
    is_ident_path(peel_conversions(expr), name)
}

/// # Returns
///
/// Whether `expr` is the plain path `name`.
fn is_ident_path(expr: &syn::Expr, name: &str) -> bool {
    matches!(
        expr,
        syn::Expr::Path(expr_path) if expr_path.qself.is_none() && expr_path.path.is_ident(name)
    )
}

/// # Returns
///
/// Whether `expr` is a literal or a message built in place, after peeling conversions: a literal
/// such as `()`, `false`, `-1`, `'x'` or `"closed"`, a `format!(..)`, or `.to_owned()` or
/// `.to_string()` of a literal or a `format!(..)`.
fn is_literal_or_message(expr: &syn::Expr) -> bool {
    match peel_conversions(expr) {
        syn::Expr::Lit(_) => true,
        syn::Expr::Tuple(expr_tuple) => expr_tuple.elems.is_empty(),
        syn::Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Neg(_),
            expr,
            ..
        }) => matches!(peel_parens(expr), syn::Expr::Lit(_)),
        syn::Expr::Macro(expr_macro) => expr_macro.mac.path.is_ident("format"),
        syn::Expr::MethodCall(method_call) => {
            matches!(
                method_call.method.to_string().as_str(),
                "to_owned" | "to_string"
            ) && method_call.args.is_empty()
                && is_literal_or_message(&method_call.receiver)
        }
        _ => false,
    }
}

/// # Returns
///
/// Whether `mac` is `anyhow!` or `format_err!`, which build an `anyhow::Error` value.
fn is_anyhow_constructor(mac: &syn::Macro) -> bool {
    macros::kind(mac) == MacroKind::Anyhow
        && mac
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "anyhow" || segment.ident == "format_err")
}

/// # Returns
///
/// The name of a closure's only parameter, if it is a plain identifier pattern.
fn closure_parameter(closure: &syn::ExprClosure) -> Option<String> {
    if closure.inputs.len() != 1 {
        return None;
    }
    match peel_pat_type(closure.inputs.first()?) {
        syn::Pat::Ident(pat_ident) if pat_ident.subpat.is_none() => {
            Some(pat_ident.ident.to_string())
        }
        _ => None,
    }
}

/// # Returns
///
/// The name of `closure`'s one parameter while it holds the error that the closure is given
/// unchanged, or [`None`] if the parameter isn't a plain immutable identifier, since a `mut`
/// binding may be changed before it is used, or if a `let` of the closure's body binds its name
/// again.
fn closure_error_parameter(closure: &syn::ExprClosure) -> Option<String> {
    let syn::Pat::Ident(pat_ident) = peel_pat_type(closure.inputs.first()?) else {
        return None;
    };
    if pat_ident.mutability.is_some() || pat_ident.by_ref.is_some() {
        return None;
    }
    closure_parameter(closure)
        .filter(|parameter| !let_bound_names(&closure.body).contains(parameter))
}

/// # Returns
///
/// The names that `closure`'s parameter patterns bind, each bound to a value of `param_origin`, or
/// to a parameter of a closure if it is [`None`].
fn closure_bound_names(closure: &syn::ExprClosure, param_origin: Option<&str>) -> Vec<BoundName> {
    closure
        .inputs
        .iter()
        .flat_map(patterns::idents)
        .map(|name| {
            let origin = param_origin.map_or_else(
                || format!("`{name}`, a parameter of a closure"),
                ToOwned::to_owned,
            );
            BoundName {
                name,
                origin,
                task_result: None,
                call_binding: None,
            }
        })
        .collect()
}

/// # Returns
///
/// The origin of a value that `name` is bound to with `let name = init;`, such as "`cursor`, bound
/// from `store.open()`", without the trailing `?` and `.await` of `init`. An `init` that can't be
/// rendered is named by its kind, such as "`r`, bound from an `if`".
fn bound_from(name: &str, init: &syn::Expr) -> String {
    let mut init = peel_parens(init);
    let mut is_awaited = false;
    loop {
        init = match init {
            syn::Expr::Try(expr_try) => peel_parens(&expr_try.expr),
            syn::Expr::Await(expr_await) => {
                is_awaited = true;
                peel_parens(&expr_await.base)
            }
            _ => break,
        };
    }
    if let syn::Expr::Async(_) = init {
        let awaited = if is_awaited { "awaited " } else { "" };
        return format!("`{name}`, bound from an {awaited}async block");
    }
    if let Some(text) = expr_text::render(init) {
        return format!("`{name}`, bound from `{text}`");
    }
    let source = match init {
        syn::Expr::Call(call) if in_place_closure(call).is_some() => "a closure called in place",
        syn::Expr::Block(_) | syn::Expr::Unsafe(_) => "a block",
        syn::Expr::If(_) => "an `if`",
        syn::Expr::Match(_) => "a `match`",
        syn::Expr::Closure(_) => "a closure",
        _ => return format!("`{name}`, whose source can't be traced"),
    };
    format!("`{name}`, bound from {source}")
}

/// # Returns
///
/// `expr` with the contents of its scopes elided, such as `{ .. }`, `async { .. }.await` or
/// `(|| ..)()`, or [`None`] if `expr` isn't a block, an `if`, a `match`, an async block or a call
/// of a closure written in place, or such a scope awaited.
fn elided_scope_text(expr: &syn::Expr) -> Option<String> {
    let text = match peel_parens(expr) {
        syn::Expr::Block(_) => "{ .. }".to_owned(),
        syn::Expr::Unsafe(_) => "unsafe { .. }".to_owned(),
        syn::Expr::If(_) => "if .. { .. }".to_owned(),
        syn::Expr::Match(_) => "match .. { .. }".to_owned(),
        syn::Expr::Async(_) => "async { .. }".to_owned(),
        syn::Expr::Await(expr_await) => format!("{}.await", elided_scope_text(&expr_await.base)?),
        syn::Expr::Call(call) if let syn::Expr::Closure(closure) = peel_parens(&call.func) => {
            let params = if closure.inputs.is_empty() { "" } else { ".." };
            let args = if call.args.is_empty() { "" } else { ".." };
            format!("(|{params}| ..)({args})")
        }
        _ => return None,
    };
    Some(text)
}

/// # Returns
///
/// The position of `closure`'s first `|`, which identifies it.
fn closure_position(closure: &syn::ExprClosure) -> Position {
    span::start_position(closure.inputs_begin.span)
}

/// # Returns
///
/// Whether `closure` returns an `Option`: its return type is an `Option`, or its value or a
/// `return` value of its body is `Some(..)` or `None`.
fn closure_returns_option(closure: &syn::ExprClosure) -> bool {
    if let syn::ReturnType::Type(_, return_type) = &closure.output
        && let syn::Type::Path(type_path) = peel_type_parens(return_type)
        && type_path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Option")
    {
        return true;
    }
    let mut exit_collector = ExitCollector::default();
    exit_collector.visit_expr(&closure.body);
    is_option_value(&closure.body) || exit_collector.returned.into_iter().any(is_option_value)
}

/// # Returns
///
/// Whether something in `closure`'s body returns a `Result`: a `?` outside nested closures and
/// async blocks, or a branch of its value or of a `return` value that [`is_result_value`] matches.
fn closure_has_result_evidence(closure: &syn::ExprClosure) -> bool {
    let mut exit_collector = ExitCollector::default();
    exit_collector.visit_expr(&closure.body);
    !exit_collector.tried.is_empty()
        || is_result_value(&closure.body)
        || exit_collector.returned.into_iter().any(is_result_value)
}

/// # Returns
///
/// Whether some branch of `expr`, through blocks, `if` and `match`, is `Ok(..)` or `Err(..)`, or a
/// method call that only a `Result` or an `Option` turned into one has: `.map_err(..)`, a context
/// adaptor that [`is_context_call`] matches, `.and_then(..)`, `.or_else(..)`, `.ok_or(..)` or
/// `.ok_or_else(..)`.
fn is_result_value(expr: &syn::Expr) -> bool {
    match peel_await_and_parens(expr) {
        syn::Expr::Call(call) => {
            call_path_last(call).is_some_and(|last| last == "Ok" || last == "Err")
        }
        syn::Expr::MethodCall(method_call) => {
            is_context_call(method_call)
                || matches!(
                    method_call.method.to_string().as_str(),
                    "map_err" | "and_then" | "or_else" | "ok_or" | "ok_or_else"
                )
        }
        syn::Expr::Block(expr_block) => {
            blocks::tail(&expr_block.block).is_some_and(is_result_value)
        }
        syn::Expr::If(expr_if) => {
            blocks::tail(&expr_if.then_branch).is_some_and(is_result_value)
                || expr_if
                    .else_branch
                    .as_ref()
                    .is_some_and(|(_, else_branch)| is_result_value(else_branch))
        }
        syn::Expr::Match(expr_match) => {
            expr_match.arms.iter().any(|arm| is_result_value(&arm.body))
        }
        _ => false,
    }
}

/// # Returns
///
/// What `declared_returns`, those of the fns that a call may call, tell together: unknown if there
/// are none or if they disagree, and what each of them tells otherwise.
fn combine_declared_returns(
    mut declared_returns: impl Iterator<Item = DeclaredReturn>,
) -> DeclaredReturn {
    let Some(first) = declared_returns.next() else {
        return DeclaredReturn::Unknown;
    };
    if declared_returns.all(|declared_return| declared_return == first) {
        first
    } else {
        DeclaredReturn::Unknown
    }
}

/// # Returns
///
/// Whether the value or a `return` value of `block` is `Some(..)` or `None`.
fn block_returns_option(block: &syn::Block) -> bool {
    let mut exit_collector = ExitCollector::default();
    exit_collector.visit_block(block);
    blocks::tail(block).is_some_and(is_option_value)
        || exit_collector.returned.into_iter().any(is_option_value)
}

/// # Returns
///
/// Whether some branch of `expr`, through blocks, `if` and `match`, is `Some(..)` or `None`.
fn is_option_value(expr: &syn::Expr) -> bool {
    match peel_parens(expr) {
        syn::Expr::Call(call) => call_path_last(call).is_some_and(|last| last == "Some"),
        syn::Expr::Path(expr_path) => expr_path.path.is_ident("None"),
        syn::Expr::Block(expr_block) => {
            blocks::tail(&expr_block.block).is_some_and(is_option_value)
        }
        syn::Expr::If(expr_if) => {
            blocks::tail(&expr_if.then_branch).is_some_and(is_option_value)
                || expr_if
                    .else_branch
                    .as_ref()
                    .is_some_and(|(_, else_branch)| is_option_value(else_branch))
        }
        syn::Expr::Match(expr_match) => {
            expr_match.arms.iter().any(|arm| is_option_value(&arm.body))
        }
        _ => false,
    }
}

/// # Returns
///
/// The async block of `expr` if it is an async block awaited directly, such as
/// `async { .. }.await`, after peeling parentheses and the future wrappers that
/// [`peel_future_wrappers`] peels, such as in `Box::pin(async { .. }).await`, or [`None`]
/// otherwise. The block is owned if a wrapper is a macro, such as `std::pin::pin!(..)`.
fn awaited_async_block(expr: &syn::Expr) -> Option<Cow<'_, syn::ExprAsync>> {
    let syn::Expr::Await(expr_await) = peel_parens(expr) else {
        return None;
    };
    match peel_future_wrappers(&expr_await.base) {
        Cow::Borrowed(syn::Expr::Async(expr_async)) => Some(Cow::Borrowed(expr_async)),
        Cow::Owned(syn::Expr::Async(expr_async)) => Some(Cow::Owned(expr_async)),
        _ => None,
    }
}

/// # Returns
///
/// The async block that `expr` runs with `block_on(..)` or `.block_on(..)`, such as
/// `rt.block_on(async { .. })`, as [`run_async_block`] finds it, or [`None`] if it runs none.
fn blocked_on_async_block(expr: &syn::Expr) -> Option<Cow<'_, syn::ExprAsync>> {
    let future = match peel_parens(expr) {
        syn::Expr::Call(call) if call_path_last(call).is_some_and(|last| last == "block_on") => {
            call.args.last()?
        }
        syn::Expr::MethodCall(method_call)
            if method_call.method == "block_on" && method_call.args.len() == 1 =>
        {
            method_call.args.first()?
        }
        _ => return None,
    };
    run_async_block(future)
}

/// # Returns
///
/// The async block that `future`, a future that the fn runs in place, such as the future of
/// `block_on(..)` or `timeout(..)`, is: the one that [`passed_async_block`] finds, or an async
/// block inside a macro wrapper, such as `std::pin::pin!(async { .. })`, parsed from the macro's
/// tokens and so owned, or [`None`] if it is none.
fn run_async_block(future: &syn::Expr) -> Option<Cow<'_, syn::ExprAsync>> {
    if let Some(expr_async) = passed_async_block(future) {
        return Some(Cow::Borrowed(expr_async));
    }
    match peel_future_wrappers(future) {
        Cow::Owned(syn::Expr::Async(expr_async)) => Some(Cow::Owned(expr_async)),
        _ => None,
    }
}

/// Sets the binding of `name` in `bindings` to `binding`, or removes it if `binding` is [`None`].
///
/// # Type Parameters
///
/// * `BindingType` - The type of what a binding records.
fn restore_binding<BindingType>(
    bindings: &mut HashMap<String, BindingType>,
    name: &str,
    binding: Option<BindingType>,
) {
    match binding {
        Some(binding) => {
            bindings.insert(name.to_owned(), binding);
        }
        None => {
            bindings.remove(name);
        }
    }
}

/// Adds to `replaced` the bindings in `newly_replaced` of the names that `replaced` doesn't hold
/// yet, so that it keeps the earliest bindings each name had.
fn add_earliest_bindings(
    replaced: &mut Vec<(String, NameBindings)>,
    newly_replaced: Vec<(String, NameBindings)>,
) {
    for (name, bindings) in newly_replaced {
        if !replaced
            .iter()
            .any(|(replaced_name, _)| *replaced_name == name)
        {
            replaced.push((name, bindings));
        }
    }
}

/// # Returns
///
/// The last segment of `call`'s callee path, or [`None`] if the callee isn't a path.
fn call_path_last(call: &syn::ExprCall) -> Option<String> {
    match peel_parens(&call.func) {
        syn::Expr::Path(expr_path) => expr_path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// # Returns
///
/// Whether `call` is `Err(..)` or `Result::Err(..)`.
fn is_err_call(call: &syn::ExprCall) -> bool {
    let syn::Expr::Path(expr_path) = peel_parens(&call.func) else {
        return false;
    };
    let segments = &expr_path.path.segments;
    segments
        .last()
        .is_some_and(|segment| segment.ident == "Err")
        && (segments.len() == 1
            || segments
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|segment| segment.ident == "Result"))
}

/// # Returns
///
/// Whether `expr` is an `Err(..)` call, after peeling conversions and the error adaptors that
/// [`peel_error_adaptors`] peels.
fn is_err_value(mut expr: &syn::Expr) -> bool {
    loop {
        let peeled = peel_error_adaptors(expr);
        match conversion_operand(peeled) {
            Some(operand) => expr = operand,
            None => return matches!(peeled, syn::Expr::Call(call) if is_err_call(call)),
        }
    }
}

/// # Returns
///
/// Whether `expr` is a path to the constructor `name`, such as `Ok` or `Result::Ok`, passed as a
/// callable, after peeling references.
fn is_constructor_path(expr: &syn::Expr, name: &str) -> bool {
    let syn::Expr::Path(expr_path) = peel_references(expr) else {
        return false;
    };
    expr_path
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == name && segment.arguments.is_none())
}

/// # Returns
///
/// Whether `expr` is the path `Ok` or `Some` passed as a callable, which wraps a value and builds
/// no error.
fn is_value_constructor_path(expr: &syn::Expr) -> bool {
    is_constructor_path(expr, "Ok") || is_constructor_path(expr, "Some")
}

/// # Returns
///
/// Whether `call` is an `Ok(..)` or `Some(..)` call, which returns no error.
fn is_ok_or_some_call(call: &syn::ExprCall) -> bool {
    call_path_last(call).is_some_and(|last| last == "Ok" || last == "Some")
}

/// # Returns
///
/// The position of the `Err` identifier of an `Err(..)` call.
fn err_position(call: &syn::ExprCall) -> Option<Position> {
    match peel_parens(&call.func) {
        syn::Expr::Path(expr_path) => expr_path
            .path
            .segments
            .last()
            .map(|segment| span::start_position(segment.ident.span())),
        _ => None,
    }
}

/// # Returns
///
/// The position of the first segment of a macro's path.
fn macro_position(mac: &syn::Macro) -> Position {
    mac.path.segments.first().map_or_else(
        || span::start_position(mac.path.span()),
        |segment| span::start_position(segment.ident.span()),
    )
}

/// Spells a call to `path` if it calls a tuple variant or a tuple struct: its last segment is in
/// upper camel case, and it isn't `Ok`, `Some` or `Err`.
///
/// # Returns
///
/// The spellings of the value the call builds, or [`None`] if `path` is no such call.
fn variant_spellings(path: &SymbolPath) -> Option<Spellings> {
    (is_upper_camel_case(path.last()) && !is_transparent_wrapper(path))
        .then(|| Spellings::of_error(path.clone(), path.parent()))
}

/// # Returns
///
/// Whether `path` is `Ok`, `Some` or `Err`, whose value wraps their argument.
fn is_transparent_wrapper(path: &SymbolPath) -> bool {
    matches!(path.last(), "Ok" | "Some" | "Err")
}

/// # Returns
///
/// The position of the start of `path`, which keys [`BodyScanner::data_constructors`].
fn path_position(path: &syn::Path) -> Position {
    span::start_position(path.span())
}

/// # Returns
///
/// The values of `expr_struct`'s fields, and the base of its `..base` if it has one.
fn struct_literal_values(expr_struct: &syn::ExprStruct) -> impl Iterator<Item = &syn::Expr> {
    expr_struct
        .fields
        .iter()
        .map(|field| &field.expr)
        .chain(expr_struct.rest.as_deref())
}

/// # Returns
///
/// The spellings of an `anyhow::Error` value.
fn anyhow_error_spellings() -> Spellings {
    Spellings::of_error(SymbolPath::anyhow_error(), Some(SymbolPath::anyhow_error()))
}

/// # Returns
///
/// `snake_case` converted to `SnakeCase`.
fn upper_camel_case(snake_case: &str) -> String {
    snake_case
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect()
}

/// # Returns
///
/// Whether `expr` is a call, a method call or a macro, after peeling `.await` and parentheses.
fn is_call(expr: &syn::Expr) -> bool {
    matches!(
        peel_await_and_parens(expr),
        syn::Expr::Call(_) | syn::Expr::MethodCall(_) | syn::Expr::Macro(_)
    )
}

/// # Returns
///
/// Whether `expr` builds an error in place, after peeling conversions: a path, call or struct
/// literal whose last path segment is in upper camel case, a call `T::ctor(..)` of an upper camel
/// case `T`, or `anyhow!(..)`.
fn is_error_constructor(expr: &syn::Expr) -> bool {
    let path = match peel_conversions(expr) {
        syn::Expr::Path(expr_path) => &expr_path.path,
        syn::Expr::Struct(expr_struct) => &expr_struct.path,
        syn::Expr::Call(call) => match peel_parens(&call.func) {
            syn::Expr::Path(expr_path) => &expr_path.path,
            _ => return false,
        },
        syn::Expr::Macro(expr_macro) => return is_anyhow_constructor(&expr_macro.mac),
        _ => return false,
    };
    let mut segments = path
        .segments
        .iter()
        .rev()
        .map(|segment| segment.ident.to_string());
    let (Some(last), qualifier) = (segments.next(), segments.next()) else {
        return false;
    };
    !matches!(last.as_str(), "Ok" | "Some" | "Err" | "None")
        && (is_upper_camel_case(&last)
            || qualifier.is_some_and(|qualifier| is_upper_camel_case(&qualifier)))
}

/// Finds an `Err(wrapping)` call in `expr` that builds an error around `binding`, such as
/// `Err(Error::Cache(error))` or `return Err(Error::Db { source: error })`, looking into `return`
/// and block statements.
///
/// # Type Parameters
///
/// * `'expr` - The lifetime of `expr`.
///
/// # Returns
///
/// The position of the `Err` identifier and the argument `wrapping`, or [`None`] if there is no
/// such call.
fn wrapping_err_call<'expr>(
    expr: &'expr syn::Expr,
    binding: &str,
) -> Option<(Position, &'expr syn::Expr)> {
    match peel_parens(expr) {
        syn::Expr::Call(call) if is_err_call(call) => {
            let wrapping = call.args.first()?;
            let wraps = match peel_conversions(wrapping) {
                syn::Expr::Call(built) => {
                    call_path_last(built).is_some_and(|last| is_upper_camel_case(&last))
                        && built.args.iter().any(|arg| mentions_ident(arg, binding))
                }
                syn::Expr::Struct(built) => built
                    .fields
                    .iter()
                    .any(|field| mentions_ident(&field.expr, binding)),
                _ => false,
            };
            if wraps {
                Some((err_position(call)?, wrapping))
            } else {
                None
            }
        }
        syn::Expr::Return(expr_return) => wrapping_err_call(expr_return.expr.as_ref()?, binding),
        syn::Expr::Block(expr_block) => expr_block.block.stmts.iter().find_map(|stmt| match stmt {
            syn::Stmt::Expr(expr, _) => wrapping_err_call(expr, binding),
            _ => None,
        }),
        _ => None,
    }
}

/// # Returns
///
/// Whether `expr` contains the plain path `name`.
fn mentions_ident(expr: &syn::Expr, name: &str) -> bool {
    let mut ident_finder = IdentFinder {
        name,
        is_found: false,
    };
    ident_finder.visit_expr(expr);
    ident_finder.is_found
}

/// # Returns
///
/// The name bound by an `Err(binding)` or `Err(binding @ subpattern)` pattern, also under a match
/// guard, or [`None`] for any other pattern.
fn err_binding(pat: &syn::Pat) -> Option<String> {
    variant_binding(pat, "Err")
}

/// # Returns
///
/// The name bound by an `Ok(binding)` or `Ok(binding @ subpattern)` pattern, also under a match
/// guard, or [`None`] for any other pattern.
fn ok_binding(pat: &syn::Pat) -> Option<String> {
    variant_binding(pat, "Ok")
}

/// # Returns
///
/// The name bound by a `<variant>(binding)` or `<variant>(binding @ subpattern)` pattern of the
/// variant named `variant`, also under a match guard, or [`None`] for any other pattern.
fn variant_binding(pat: &syn::Pat, variant: &str) -> Option<String> {
    let pat = match pat {
        syn::Pat::Guard(pat_guard) => &*pat_guard.pat,
        _ => pat,
    };
    let syn::Pat::TupleStruct(pat_tuple_struct) = pat else {
        return None;
    };
    let is_variant_path = pat_tuple_struct
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == variant);
    if !is_variant_path || pat_tuple_struct.elems.len() != 1 {
        return None;
    }
    match pat_tuple_struct.elems.first()? {
        syn::Pat::Ident(pat_ident) => Some(pat_ident.ident.to_string()),
        _ => None,
    }
}

/// # Returns
///
/// `pat` without a type annotation, so `r: Result<u8, Error>` gives `r`.
fn peel_pat_type(pat: &syn::Pat) -> &syn::Pat {
    match pat {
        syn::Pat::Type(pat_type) => &pat_type.pat,
        _ => pat,
    }
}

/// # Returns
///
/// The name that `pat` binds to the whole matched value, also under a match guard: `binding`, also
/// `mut` or `ref`, or `binding @ subpattern` unless the subpattern matches only `Ok` values, as
/// [`is_ok_only_pattern`] decides. [`None`] for any other pattern.
fn whole_value_binding(pat: &syn::Pat) -> Option<String> {
    match pat {
        syn::Pat::Guard(pat_guard) => whole_value_binding(&pat_guard.pat),
        syn::Pat::Paren(pat_paren) => whole_value_binding(&pat_paren.pat),
        syn::Pat::Ident(pat_ident)
            if pat_ident
                .subpat
                .as_ref()
                .is_none_or(|(_, subpat)| !is_ok_only_pattern(subpat)) =>
        {
            Some(pat_ident.ident.to_string())
        }
        _ => None,
    }
}

/// # Returns
///
/// Whether `pat` matches only `Ok` values: an `Ok(..)` pattern, also in parentheses, or an
/// or-pattern of only those.
fn is_ok_only_pattern(pat: &syn::Pat) -> bool {
    match pat {
        syn::Pat::Paren(pat_paren) => is_ok_only_pattern(&pat_paren.pat),
        syn::Pat::Or(pat_or) => pat_or.cases.iter().all(is_ok_only_pattern),
        syn::Pat::TupleStruct(pat_tuple_struct) => pat_tuple_struct
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Ok"),
        _ => false,
    }
}

/// # Returns
///
/// Whether `arm` matches every `Err` value, so no later arm sees one: it has no guard, and its
/// pattern is `Err(_)`, `Err(..)`, or `Err(binding)` with no subpattern or with `_` as its
/// subpattern.
fn catches_every_error(arm: &syn::Arm) -> bool {
    let syn::Pat::TupleStruct(pat_tuple_struct) = &arm.pat else {
        return false;
    };
    let is_err_path = pat_tuple_struct
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "Err");
    if !is_err_path || pat_tuple_struct.elems.len() != 1 {
        return false;
    }
    match pat_tuple_struct.elems.first() {
        Some(syn::Pat::Wild(_) | syn::Pat::Rest(_)) => true,
        Some(syn::Pat::Ident(pat_ident)) => pat_ident
            .subpat
            .as_ref()
            .is_none_or(|(_, subpat)| matches!(&**subpat, syn::Pat::Wild(_))),
        _ => false,
    }
}

/// # Returns
///
/// The `let` expressions of an `if` condition, looking through `&&` let-chains.
fn let_chain(cond: &syn::Expr) -> Vec<&syn::ExprLet> {
    match peel_parens(cond) {
        syn::Expr::Let(expr_let) => vec![expr_let],
        syn::Expr::Binary(expr_binary) if matches!(expr_binary.op, syn::BinOp::And(_)) => {
            let mut found = let_chain(&expr_binary.left);
            found.extend(let_chain(&expr_binary.right));
            found
        }
        _ => Vec::new(),
    }
}

/// Decides whether `expr` passes `binding` on, up to a conversion or an anyhow context.
///
/// * `Err(binding)`, `Err(binding.into())`, `Err(X::from(binding))`, `Err(binding.clone())` and
///   `Err(anyhow!(binding))` pass it on as their argument.
/// * So do `Err(binding.context(..))` and `Err(binding.with_context(..))`.
/// * `Err(binding).context(..)`, `Err(binding).with_context(..)` and `bail!(binding)` pass it on in
///   an anyhow context.
/// * So do `return` of any of these, and a block with such a statement.
///
/// # Type Parameters
///
/// * `'expr` - The lifetime of `expr`.
///
/// # Returns
///
/// The positions of the `Err` calls and anyhow macros that pass the binding on and how they pass
/// it, or [`None`] if `expr` doesn't pass it on.
fn forwarded_binding_sites<'expr>(
    expr: &'expr syn::Expr,
    binding: &str,
) -> Option<ForwardedBinding<'expr>> {
    match peel_parens(expr) {
        syn::Expr::Call(call) if is_err_call(call) => {
            let passed = call.args.first()?;
            let arg = peel_clones(passed);
            let mut sites = vec![err_position(call)?];
            if is_ident_path(arg, binding) || is_context_of(arg, binding) {
                return Some(ForwardedBinding {
                    sites,
                    passed: PassedBinding::Argument { arg: passed },
                });
            }
            if let syn::Expr::Macro(expr_macro) = arg
                && is_anyhow_macro_of(&expr_macro.mac, "anyhow", binding)
            {
                sites.push(macro_position(&expr_macro.mac));
                return Some(ForwardedBinding {
                    sites,
                    passed: PassedBinding::Argument { arg: passed },
                });
            }
            None
        }
        syn::Expr::MethodCall(method_call) if is_context_call(method_call) => {
            match peel_parens(&method_call.receiver) {
                syn::Expr::Call(call)
                    if is_err_call(call)
                        && call
                            .args
                            .first()
                            .is_some_and(|arg| is_ident_path(peel_conversions(arg), binding)) =>
                {
                    Some(ForwardedBinding {
                        sites: vec![err_position(call)?],
                        passed: PassedBinding::Context,
                    })
                }
                _ => None,
            }
        }
        syn::Expr::Return(expr_return) => {
            forwarded_binding_sites(expr_return.expr.as_ref()?, binding)
        }
        syn::Expr::Macro(expr_macro) => macro_forwarded_binding_site(&expr_macro.mac, binding),
        syn::Expr::Block(expr_block) => block_forwarded_binding_sites(&expr_block.block, binding),
        _ => None,
    }
}

/// # Returns
///
/// Whether `expr` is `binding.context(..)` or `binding.with_context(..)`, after peeling conversions
/// of `binding`.
fn is_context_of(expr: &syn::Expr, binding: &str) -> bool {
    matches!(
        expr,
        syn::Expr::MethodCall(method_call) if is_context_call(method_call)
            && is_ident_path(peel_conversions(&method_call.receiver), binding)
    )
}

/// # Returns
///
/// Whether `method_call` wraps its receiver's error in an anyhow context: a call of `context` or
/// `with_context` with exactly one argument. A call with any other number of arguments is an
/// ordinary method call, such as one of a same-file `fn context(&self)`.
fn is_context_call(method_call: &syn::ExprMethodCall) -> bool {
    is_context_adaptor(&method_call.method.to_string(), method_call.args.len())
}

/// # Returns
///
/// Whether a call of the method `method` with `arg_count` arguments wraps its receiver's error in
/// an anyhow context, as [`is_context_call`] decides.
fn is_context_adaptor(method: &str, arg_count: usize) -> bool {
    matches!(method, "context" | "with_context") && arg_count == 1
}

/// # Type Parameters
///
/// * `'block` - The lifetime of `block`.
///
/// # Returns
///
/// The sites of the first statement of `block` that passes `binding` on, as in
/// [`forwarded_binding_sites`].
fn block_forwarded_binding_sites<'block>(
    block: &'block syn::Block,
    binding: &str,
) -> Option<ForwardedBinding<'block>> {
    block.stmts.iter().find_map(|stmt| match stmt {
        syn::Stmt::Expr(expr, _) => forwarded_binding_sites(expr, binding),
        syn::Stmt::Macro(stmt_macro) => macro_forwarded_binding_site(&stmt_macro.mac, binding),
        syn::Stmt::Local(_) | syn::Stmt::Item(_) => None,
    })
}

/// # Returns
///
/// The position of `mac` if it is `bail!(binding)`, which passes the binding on in an anyhow
/// context.
fn macro_forwarded_binding_site(
    mac: &syn::Macro,
    binding: &str,
) -> Option<ForwardedBinding<'static>> {
    is_anyhow_macro_of(mac, "bail", binding).then(|| ForwardedBinding {
        sites: vec![macro_position(mac)],
        passed: PassedBinding::Context,
    })
}

/// # Returns
///
/// Whether `mac` is the anyhow macro `name` invoked with `binding` as its only token.
fn is_anyhow_macro_of(mac: &syn::Macro, name: &str, binding: &str) -> bool {
    let token_trees: Vec<TokenTree> = mac.tokens.clone().into_iter().collect();
    macros::kind(mac) == MacroKind::Anyhow
        && mac
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == name)
        && matches!(token_trees.as_slice(), [TokenTree::Ident(ident)] if ident == binding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::errors_doc::items;

    /// Scans the `Result` fn named `subject` in `source_text`.
    ///
    /// # Returns
    ///
    /// The fn's body facts.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse or has no `Result` fn named `subject`.
    fn facts_of(source_text: &str) -> BodyFacts {
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let fn_item = items::collect(&syntax_tree, false)
            .into_iter()
            .find(|fn_item| fn_item.name == "subject")
            .expect("a `Result` fn named `subject`");
        scan(&fn_item, &file_index)
    }

    /// # Returns
    ///
    /// The paths of the nested callees of `facts`.
    fn nested_paths(facts: &BodyFacts) -> HashSet<SymbolPath> {
        facts
            .nested_callees
            .iter()
            .map(|callee_path| callee_path.path.clone())
            .collect()
    }

    /// # Returns
    ///
    /// The paths of the spellings of `callee`, joined with `|`.
    fn spelled_callee(callee: &CalleeSpellings) -> String {
        callee
            .paths()
            .iter()
            .map(|callee_path| callee_path.path.to_string())
            .collect::<Vec<_>>()
            .join("|")
    }

    fn spelled(spellings: &Spellings) -> String {
        spellings
            .paths()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("|")
    }

    /// # Returns
    ///
    /// `mapping` as a suffix of an obligation: nothing if the error is unchanged, ` as <target>`
    /// for a conversion, with `?` for an unknown target, ` in context` for an anyhow context,
    /// ` into <errors>` for a mapping into errors, and ` several <errors>` for a mapping in several
    /// ways, with `+?` if some are unnamed.
    fn mapped(mapping: &Mapping) -> String {
        match mapping {
            Mapping::Into { errors } => format!(
                " into {}",
                errors.iter().map(spelled).collect::<Vec<_>>().join(",")
            ),
            Mapping::Several { built, has_unnamed } => format!(
                " several {}{}",
                built.iter().map(spelled).collect::<Vec<_>>().join(","),
                if *has_unnamed { "+?" } else { "" }
            ),
            Mapping::Unchanged => String::new(),
            Mapping::Converted { target } => format!(
                " as {}",
                target
                    .as_ref()
                    .map_or_else(|| "?".to_owned(), ToString::to_string)
            ),
            Mapping::Context => " in context".to_owned(),
        }
    }

    fn obligations_of(source_text: &str) -> Vec<String> {
        facts_of(source_text)
            .obligations
            .iter()
            .map(|obligation| match &obligation.kind {
                ObligationKind::Direct { error, mapping } => {
                    format!("direct {}{}", spelled(error), mapped(mapping))
                }
                ObligationKind::Forward { callee, mapping } => {
                    format!("forward {}{}", spelled_callee(callee), mapped(mapping))
                }
                ObligationKind::Either { callee, errors } => format!(
                    "either {} {}",
                    spelled_callee(callee),
                    errors.iter().map(spelled).collect::<Vec<_>>().join(",")
                ),
                ObligationKind::EitherUnknown { callee, .. } => {
                    format!("either-unknown {}", spelled_callee(callee))
                }
                ObligationKind::HelperError { helper, error_type } => format!(
                    "helper-error {} {}",
                    spelled(helper),
                    error_type
                        .as_ref()
                        .map_or_else(|| "?".to_owned(), ToString::to_string)
                ),
                ObligationKind::ReturnedFrom {
                    builder,
                    error_type,
                    mapping,
                } => format!(
                    "returned-from {}{} {}{}",
                    builder.path,
                    if builder.form == CallForm::Local {
                        " (param)"
                    } else {
                        ""
                    },
                    error_type
                        .as_ref()
                        .map_or_else(|| "?".to_owned(), ToString::to_string),
                    mapped(mapping)
                ),
            })
            .collect()
    }

    fn subject(body: &str) -> String {
        format!("fn subject() -> Result<(), Error> {{\n{body}\n}}")
    }

    /// # Returns
    ///
    /// The obligations of the fn `subject` in `source_text`, as [`obligations_of`] gives them, each
    /// after its position as `line:column`.
    fn positioned_obligations_of(source_text: &str) -> Vec<String> {
        facts_of(source_text)
            .obligations
            .iter()
            .zip(obligations_of(source_text))
            .map(|(obligation, described)| {
                format!(
                    "{}:{} {described}",
                    obligation.position.line, obligation.position.column
                )
            })
            .collect()
    }

    /// # Returns
    ///
    /// The calls of `let` bindings of fn paths in the fn `subject` in `source_text`, each as
    /// `line:column name path`.
    fn fn_path_binding_calls_of(source_text: &str) -> Vec<String> {
        facts_of(source_text)
            .fn_path_binding_calls
            .iter()
            .map(|call| {
                format!(
                    "{}:{} {} {}",
                    call.position.line, call.position.column, call.name, call.path
                )
            })
            .collect()
    }

    /// # Returns
    ///
    /// The opaque sites of `facts`, each as `line:column`, followed by its scope's kind if it is
    /// nested.
    fn sites(facts: &BodyFacts) -> Vec<String> {
        facts
            .opaque_sites
            .iter()
            .map(|opaque_site| {
                let position = format!(
                    "{}:{}",
                    opaque_site.position.line, opaque_site.position.column
                );
                opaque_site
                    .nested_scope
                    .map_or_else(|| position.clone(), |kind| format!("{position} {kind:?}"))
            })
            .collect()
    }

    /// # Returns
    ///
    /// The opaque sites of the fn `subject` in `source_text`, as [`sites`] gives them.
    fn sites_of(source_text: &str) -> Vec<String> {
        sites(&facts_of(source_text))
    }

    /// # Returns
    ///
    /// The descriptions of the opaque sites of the fn `subject` in `source_text`, by position.
    fn descriptions_of(source_text: &str) -> Vec<String> {
        facts_of(source_text)
            .opaque_sites
            .into_iter()
            .map(|opaque_site| opaque_site.description)
            .collect()
    }

    #[test]
    fn constructed_errors_are_direct() {
        let source_text = subject(
            "if a { return Err(Error::A); }\nif b { return Err(Error::B(1)); }\nif c { \
             Err(Error::C { code: 1 })?; }\nErr(Error::D.into())",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "direct Error::A",
                "direct Error::B",
                "direct Error::C",
                "direct Error::D"
            ]
        );
    }

    #[test]
    fn ok_or_returns_its_argument_and_not_its_receiver() {
        let source_text =
            subject("self.find().ok_or(Error::A)?;\nlookup().ok_or_else(|| Error::B(1))?;\nOk(())");
        assert_eq!(
            obligations_of(&source_text),
            ["direct Error::A", "direct Error::B"]
        );
    }

    #[test]
    fn question_marks_on_calls_forward_their_callee() {
        let source_text = subject(
            "foo()?;\nbar().await?;\nself.baz()?;\nType::qux()?;\nquux().map(|x| x)?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward foo",
                "forward bar",
                "forward baz",
                "forward Type::qux",
                "forward quux"
            ]
        );
    }

    #[test]
    fn map_err_conversions_forward_and_constructors_map() {
        let source_text = subject(
            &[
                "a().map_err(Into::into)?;",
                "b().map_err(Error::from)?;",
                "c().map_err(Error::Wrap)?;",
                "d().map_err(|e| Error::Wrap(e.to_string()))?;",
                "e().map_err(|e| e.into())?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward a as Error",
                "forward b as Error",
                "either c Error::Wrap",
                "either d Error::Wrap",
                "forward e as Error"
            ]
        );
    }

    #[test]
    fn explicit_conversions_and_contexts_are_mappings_of_the_forward() {
        let source_text = subject(
            &[
                "a().map_err(Into::into)?;",
                "b().map_err(From::from)?;",
                "c().map_err(Other::from)?;",
                "d().map_err(|e| e)?;",
                "e().map_err(|e| Other::from(e))?;",
                "f().map_err(Box::new)?;",
                "g().context(\"x\")?;",
                "h().with_context(|| \"x\")?;",
                "i()?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward a as Error",
                "forward b as Error",
                "forward c as Other",
                "forward d",
                "forward e as Other",
                "forward f as Error",
                "forward g in context",
                "forward h in context",
                "forward i",
            ]
        );
        let unknown_own_type =
            "fn subject() -> DbResult<()> {\nload().map_err(Into::into)?;\nErr(X::V.into())\n}";
        assert_eq!(
            obligations_of(unknown_own_type),
            ["forward load as ?", "direct X::V as ?"]
        );
    }

    #[test]
    fn errors_returned_directly_record_explicit_conversions_and_outermost_variants() {
        let source_text = subject(
            "if a { return Err(DbError::Corrupted.into()); }\nif b { return Err(Error::A.into()); \
             }\nif c { return Err(Outer::V(Inner::X)); }\nif d { Err(Other::X)?; \
             }\nx.ok_or(Other::Y)?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "direct DbError::Corrupted as Error",
                "direct Error::A",
                "direct Outer::V",
                "direct Other::X",
                "direct Other::Y",
            ]
        );
    }

    #[test]
    fn anyhow_fns_apply_no_from_conversion_of_the_file() {
        let source_text = concat!(
            "enum Error { Db(DbError) }\n",
            "impl From<DbError> for Error {\n",
            "    fn from(error: DbError) -> Self { Self::Db(error) }\n",
            "}\n",
            "use anyhow::Result;\n",
            "fn subject() -> Result<()> {\n",
            "    Err(DbError::Corrupted)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), ["direct DbError::Corrupted"]);
        assert_eq!(
            obligations_of(&source_text.replace("Result<()>", "Result<(), Error>")),
            ["direct Error::Db|DbError::Corrupted"]
        );
    }

    #[test]
    fn err_parameters_wrapped_in_a_variant_map_the_receivers_error() {
        assert_eq!(
            obligations_of(&subject("load().or_else(|e| Err(Error::W(e)))?;\nOk(())")),
            ["either load Error::W"]
        );
        assert_eq!(
            obligations_of(&subject(
                "match load() {\nErr(e) => if c { Err(Error::W(e)) } else { Err(e) },\nOk(v) => \
                 Ok(v),\n}"
            )),
            ["either load Error::W", "forward load"]
        );
    }

    #[test]
    fn helpers_resolve_one_level_deep() {
        let source_text = format!(
            "fn to_transport_error(e: E) -> SchedulerError {{ SchedulerError::Transport(e) }}\nfn \
             unsupported_type_error() -> Error {{ if x {{ return Error::Unsupported; }} \
             Error::Other }}\n{}",
            subject(
                "a().map_err(to_transport_error)?;\nlet to_status = |e| \
                 Status::internal(e);\nb().map_err(to_status)?;\nif x { return \
                 Err(unsupported_type_error()); }\nc().map_err(unknown_helper)?;\nOk(())"
            )
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "either a SchedulerError::Transport",
                "either b Status|Status::Internal|Status::internal",
                "direct Error::Other",
                "direct Error::Unsupported",
                "either-unknown c",
            ]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn anyhow_context_and_macros() {
        let source_text = subject(
            "a().context(\"a\")?;\nvalue.context(\"v\")?;\nensure!(ok, \"not ok\");\nlet error = \
             anyhow!(\"built\");\nbail!(\"failed\")",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward a in context",
                "direct anyhow::Error",
                "direct anyhow::Error"
            ]
        );
        assert_eq!(sites_of(&source_text), ["3:19"]);
    }

    #[test]
    fn context_adaptors_take_exactly_one_argument() {
        for (body, expected) in [
            ("x.context()?;\nOk(())", vec!["forward context"]),
            (
                "x.context(tracer, \"c\")?;\nOk(())",
                vec!["forward context"],
            ),
            ("x.with_context()?;\nOk(())", vec!["forward with_context"]),
            ("let r = x.context();\nr?;\nOk(())", vec!["forward context"]),
            (
                "run(|| x.context())?;\nOk(())",
                vec!["forward run", "forward context"],
            ),
            (
                "load().context(\"c\")?;\nOk(())",
                vec!["forward load in context"],
            ),
            (
                "load().with_context(|| \"c\")?;\nOk(())",
                vec!["forward load in context"],
            ),
            (
                "match load() { Ok(v) => Ok(v), Err(e) => Err(e).context(\"c\") }",
                vec!["forward load in context"],
            ),
            (
                "match load() { Ok(v) => Ok(v), Err(e) => Err(e.context(\"c\")) }",
                vec!["forward load in context"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn anyhow_macros_in_a_return_position_are_direct() {
        let source_text = subject(
            "if a { return Err(anyhow!(\"a\")); }\nlookup().ok_or_else(|| \
             anyhow::anyhow!(\"b\"))?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["direct anyhow::Error", "direct anyhow::Error"]
        );
    }

    #[test]
    fn block_on_and_timeout_see_through_to_the_inner_call() {
        let source_text = subject(
            "runtime.block_on(provider.provide()).context(\"c\")?;\ntimeout(d, \
             self.f()).await.map_err(|_| Error::Timeout)??;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward provide in context",
                "forward f",
                "either timeout Error::Timeout"
            ]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn variables_fields_handles_and_sinks_are_opaque_sites() {
        for body in [
            "value?;\nOk(())",
            "self.field?;\nOk(())",
            "handle.await??;\nOk(())",
            "(self.callback)(x)?;\nOk(())",
            "r.into()",
            "items.collect::<Result<Vec<_>, _>>()?;\nOk(())",
            "futures::future::try_join_all(futures).await?;\nOk(())",
            "Err(error)",
            "let r = value;\nr",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(facts.obligations, [], "obligations of `{body}`");
            assert!(facts.has_own_depth_opaque_site(), "opaque site of `{body}`");
        }
    }

    #[test]
    fn untraced_spawned_handles_and_converted_variables_are_opaque_sites() {
        for body in [
            "let x = Listener::spawn(a, b).await??;\nOk(())",
            "(|| Listener::spawn(a, b))().await??;\nOk(())",
            "Err(error.into())",
            "Err(Error::from(error))",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(facts.obligations, [], "obligations of `{body}`");
            assert!(facts.has_own_depth_opaque_site(), "opaque site of `{body}`");
        }
    }

    #[test]
    fn recursive_calls_forward_nothing() {
        let source_text = subject(
            "subject()?;\nSelf::subject()?;\nself.subject()?;\nself.inner.subject()?;\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["forward subject"]);
    }

    #[test]
    fn tail_calls_and_tail_matches_forward() {
        assert_eq!(
            obligations_of(&subject("self.inner.do_it().await")),
            ["forward do_it"]
        );
        assert_eq!(
            obligations_of(&subject(
                "match kind { A => first(), B => Ok(()), _ => second() }"
            )),
            ["forward first", "forward second"]
        );
        assert_eq!(
            obligations_of(&subject("table.get(&id).map_or(Err(Error::A), |_| Ok(()))")),
            ["direct Error::A"]
        );
        assert_eq!(
            obligations_of(&subject("handle.await.expect(\"joined\")")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn match_forwarding_passes_the_binding_on() {
        let source_text = subject(
            "match self.start(id).await {\nOk(_) | Err(Error::Invalid(_)) => {}\nErr(error) => \
             return Err(error.into()),\n}\nif let Err(e) = process(x).await && !stale(&e) \
             {\nbail!(e);\n}\nmatch other() { Err(e) => Err(Error::Wrap(e)), Ok(v) => Ok(v) }",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward start as Error",
                "forward process in context",
                "either other Error::Wrap"
            ]
        );
        let facts = facts_of(&source_text);
        assert_eq!(sites(&facts), Vec::<String>::new());
    }

    #[test]
    fn nested_scopes_do_not_return_from_the_fn() {
        let source_text = subject(
            "let f = || foo()?;\nlet g = async { bar()?; Err(Error::A) };\nlet s = stream! { \
             baz()?; };\nfn inner() -> Result<(), E> { qux()?; Ok(()) }\nOk(())",
        );
        let facts = facts_of(&source_text);
        assert_eq!(facts.obligations, []);
        for mention in ["foo", "bar", "baz", "Error::A"] {
            let path = SymbolPath::parse(mention).expect("valid path");
            assert!(facts.mentions.contains(&path), "mention `{mention}`");
        }
        let nested_fn_call = SymbolPath::parse("qux").expect("valid path");
        assert!(!facts.mentions.contains(&nested_fn_call));
    }

    #[test]
    fn paths_in_value_positions_of_constructors_are_data_mentions() {
        let facts = facts_of(&subject(
            "stash(Inner::Y);\nlet _ = Some(Inner::B);\nlet make = || \
             Outer::State(Inner::G);\nErr(A::V(B::W(C::X), Outer::S { cause: Inner::X, \
             ..Inner::BASE }, pick(Inner::Z), Error::from(Mid::W(Inner::Q)), \
             Status::internal(Inner::E), xs.iter().map(|_| Inner::F).count()))",
        ));
        let path = |text: &str| SymbolPath::parse(text).expect("valid path");
        for mention in [
            "stash",
            "Inner::Y",
            "Inner::B",
            "Outer::State",
            "A::V",
            "pick",
            "Inner::Z",
            "Error::from",
            "Inner::F",
        ] {
            assert!(
                facts.mentions.contains(&path(mention)),
                "mention `{mention}`"
            );
        }
        for data in [
            "Inner::G",
            "B::W",
            "C::X",
            "Outer::S",
            "Inner::X",
            "Inner::BASE",
            "Mid::W",
            "Inner::Q",
            "Inner::E",
        ] {
            assert!(!facts.mentions.contains(&path(data)), "data `{data}`");
        }
        let data_mentions: Vec<String> = facts
            .data_mentions
            .iter()
            .map(|data_mention| {
                let constructors: Vec<String> = data_mention
                    .constructors
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                format!("{} [{}]", data_mention.path, constructors.join(", "))
            })
            .collect();
        assert_eq!(
            data_mentions,
            [
                "Inner::G [Outer::State]",
                "B::W [A::V]",
                "C::X [A::V, B::W]",
                "Outer::S [A::V]",
                "Inner::X [A::V, Outer::S]",
                "Inner::BASE [A::V, Outer::S]",
                "Mid::W [A::V]",
                "Inner::Q [A::V, Mid::W]",
                "Status::internal [A::V]",
                "Inner::E [A::V, Status]",
            ]
        );
        let in_place = facts_of(&subject("(|| Err(Outer::State(Inner::G)))()?;\nOk(())"));
        assert_eq!(
            in_place.data_mentions,
            [DataMention {
                path: path("Inner::G"),
                constructors: vec![path("Outer::State")],
            }]
        );
    }

    #[test]
    fn patterns_are_not_mentions() {
        let facts = facts_of(&subject("match r { Err(Error::X) => {} _ => {} }\nOk(())"));
        let pattern_path = SymbolPath::parse("Error::X").expect("valid path");
        assert!(!facts.mentions.contains(&pattern_path));
    }

    #[test]
    fn macro_bodies_are_scanned_by_kind() {
        let source_text = subject(
            "tokio::select! {\nbiased;\nSome(m) = rx.recv(), if open => { self.handle(m).await?; \
             }\nelse => {}\n}\nif matches!(r, Err(Error::Y)) {}\nassert_eq!(r, \
             Err(Error::Z));\nassert!(check()?);\nlet v = vec![foo()?];\njson!({ \"k\": hidden \
             });\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["forward handle", "forward check", "forward foo"]
        );
        let hidden = SymbolPath::parse("hidden").expect("valid path");
        assert!(facts_of(&source_text).mentions.contains(&hidden));
    }

    #[test]
    fn wrapped_variants_constructors_and_builder_chains_have_alternative_spellings() {
        let source_text = format!(
            "impl Error {{ fn not_found(id: u8) -> Self {{ Self(id) }} }}\n{}",
            subject(
                "if a { return Err(Outer::Wrap(Inner::Leaf)); }\nif b { return \
                 Err(Error::not_found(id)); \
                 }\ncollection.find(filter).with_options(options).await?;\nOk(())",
            )
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "direct Outer::Wrap",
                "direct Error|Error::NotFound|Error::not_found",
                "forward with_options|find"
            ]
        );
    }

    #[test]
    fn built_errors_are_spelled_by_their_outermost_constructor() {
        let sites: [(&str, &[&str]); 13] = [
            ("if c {{ return Err({}); }}\nOk(())", &[]),
            ("Err({})", &[]),
            ("if c {{ Err({})?; }}\nOk(())", &[]),
            (
                "match load() {{\nOk(()) => Ok(()),\nErr(_) => Err({}),\n}}",
                &[],
            ),
            ("x.ok_or({})?;\nOk(())", &[]),
            ("x.ok_or_else(|| {})?;\nOk(())", &[]),
            ("let make = || {};\nx.ok_or_else(make)?;\nOk(())", &[]),
            ("let make = || {};\nErr(make())", &[]),
            ("let error = {};\nErr(error)", &[]),
            ("{}\nErr(invalid())", &[]),
            ("retry(|| Err({}))?;\nOk(())", &["forward retry"]),
            ("async {{ Err({}) }}.await?;\nOk(())", &[]),
            (
                "tokio::spawn(async move {{ Err({}) }}).await??;\nOk(())",
                &["direct tokio::task::JoinError"],
            ),
        ];
        let arguments = [
            "Inner::X",
            "B::W(C::X)",
            "Detail::new(1)",
            "String::new()",
            "format!(\"x\")",
            "cause",
            "if c { Inner::X } else { Inner::Y }",
            "match k { Kind::A => Inner::X, _ => Inner::Y }",
            "Inner::X.into()",
            "Box::new(Inner::X)",
        ];
        for (site, others) in sites {
            for argument in arguments {
                let error = format!("Outer::V({argument})");
                let source_text = if site.starts_with("{}") {
                    format!(
                        "fn invalid() -> Outer {{\n{error}\n}}\n{}",
                        subject(&site.replace("{}", "let cause = Inner::X;"))
                    )
                } else {
                    subject(&format!(
                        "let cause = Inner::X;\n{}",
                        site.replace("{}", &error)
                            .replace("{{", "{")
                            .replace("}}", "}")
                    ))
                };
                let mut obligations = obligations_of(&source_text);
                obligations.sort();
                let mut expected: Vec<String> = others
                    .iter()
                    .map(ToString::to_string)
                    .chain(["direct Outer::V".to_owned()])
                    .collect();
                expected.sort();
                assert_eq!(obligations, expected, "{source_text}");
            }
        }
        for (error, expected) in [
            ("Self::V(Inner::X)", "direct Self::V"),
            ("Wrapper(Inner::X)", "direct Wrapper"),
            ("Outer::S { cause: Inner::X }", "direct Outer::S"),
            ("Outer::S { cause: Outer::V(Inner::X) }", "direct Outer::S"),
            ("Mid::W(Inner::X).into()", "direct Mid::W as Error"),
            ("Into::into(Mid::W(Inner::X))", "direct Mid::W as Error"),
            ("Error::from(Mid::W(Inner::X))", "direct Mid::W as Error"),
            ("Box::new(Mid::W(Inner::X))", "direct Mid::W as Error"),
        ] {
            let source_text = subject(&format!("Err({error})"));
            assert_eq!(obligations_of(&source_text), [expected], "{error}");
        }
    }

    #[test]
    fn err_values_that_do_not_leave_the_fn_are_not_direct() {
        let source_text = subject(
            "tx.send(Err(Error::Cancelled));\nresults.push(Err(Error::Timeout));\nif value == \
             Err(Error::NotFound) {}\nlet r: Result<(), Error> = Err(Error::Bound);\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn calls_of_closure_bindings_run_the_closure() {
        let source_text = subject("let fetch = |key| load(key);\nfetch(1)?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward load"]);
        let source_text = subject("let fetch = |key| key + 1;\nfetch(1)?;\nOk(())");
        assert_eq!(obligations_of(&source_text), Vec::<String>::new());
        assert_eq!(sites_of(&source_text), ["3:9"]);
    }

    #[test]
    fn unqualified_calls_in_associated_fns_are_not_recursive() {
        let source_text = concat!(
            "impl S {\n",
            "fn subject(&self) -> Result<(), Error> {\n",
            "subject(self.raw)?;\n",
            "Self::subject(&self.inner)?;\n",
            "self.subject()?;\n",
            "Ok(())\n",
            "}\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), ["forward subject"]);
    }

    #[test]
    fn and_then_forwards_both_sides_and_or_else_only_its_fn() {
        let source_text = subject(
            "first().and_then(|v| second(v))?;\nthird().or_else(|_| \
             fallback())?;\nfourth().and_then(Self::fifth)?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward first",
                "forward second",
                "forward fallback",
                "forward fourth",
                "forward Self::fifth"
            ]
        );
    }

    #[test]
    fn try_join_forwards_its_futures() {
        let source_text = subject("tokio::try_join!(a(), self.b())?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward a", "forward b"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn macros_whose_result_leaves_the_fn_forward_the_macro() {
        let source_text = subject(
            "write!(f, \"a\")?;\nwrite!(f, \
             \"b\").map_err(Error::Fmt)?;\nformat::render!(x).await?;\nlet r = emit!(x);\nr?;\nif \
             done { return writeln!(out); }\nwriteln!(out, \"x\")",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward write!",
                "either write! Error::Fmt",
                "forward format::render!",
                "forward emit!",
                "forward writeln!",
                "forward writeln!",
            ]
        );
        let facts = facts_of(&source_text);
        assert_eq!(sites(&facts), Vec::<String>::new());
        let write_macro = SymbolPath::parse("write!").expect("valid path");
        assert!(facts.mentions.contains(&write_macro));
    }

    #[test]
    fn macros_in_unwrapped_closures_and_tasks_are_callees_like_calls() {
        let cases = [
            (
                "retry(|| json!(x))?;\nOk(())",
                vec!["forward retry", "forward json!"],
            ),
            (
                "retry(|| { write!(f, \"x\")?; Ok(()) })?;\nOk(())",
                vec!["forward retry", "forward write!"],
            ),
            ("my_macro!(|| load())?;\nOk(())", vec!["forward my_macro!"]),
            (
                "tokio::spawn(async move { emit!(x) }).await??;\nOk(())",
                vec!["forward emit!", "direct tokio::task::JoinError"],
            ),
            (
                "let f = || write!(out, \"x\");\nf()?;\nOk(())",
                vec!["forward write!"],
            ),
            (
                "let f = || write!(out, \"x\");\nretry(f)?;\nOk(())",
                vec!["forward retry", "forward write!"],
            ),
        ];
        for (body, expected) in cases {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                expected,
                "obligations of `{body}`"
            );
            assert_eq!(
                sites_of(&source_text),
                Vec::<String>::new(),
                "sites of `{body}`"
            );
        }
    }

    #[test]
    fn handled_macros_are_no_callees() {
        let cases = [
            ("bail!(\"failed\")", vec!["direct anyhow::Error"]),
            ("Err(anyhow!(\"failed\"))", vec!["direct anyhow::Error"]),
            (
                "tokio::try_join!(a(), b())?;\nOk(())",
                vec!["forward a", "forward b"],
            ),
            (
                "tokio::select! {\n_ = token.cancelled() => self.stop().await,\n}",
                vec!["forward stop"],
            ),
            ("todo!()", vec![]),
            ("if x { unreachable!() }\nOk(())", vec![]),
            ("Err(format!(\"x\"))", vec![]),
        ];
        for (body, expected) in cases {
            assert_eq!(
                obligations_of(&subject(body)),
                expected,
                "obligations of `{body}`"
            );
        }
        let source_text = subject(
            "tokio::time::timeout(d, async { tokio::join!(a(), b()) }).await.map_err(|_| \
             Error::Timeout)?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["either tokio::time::timeout Error::Timeout"]
        );
        let source_text = subject("let (a, b) = tokio::join!(x(), y());\na?;\nOk(())");
        assert_eq!(obligations_of(&source_text), Vec::<String>::new());
        assert_eq!(sites_of(&source_text), ["3:2"]);
    }

    #[test]
    fn select_arm_bodies_in_a_return_position_are_returned() {
        let source_text = subject(
            "tokio::select! {\n_ = token.cancelled() => Err(Error::Cancelled),\nr = self.run() => \
             r,\n}",
        );
        assert_eq!(obligations_of(&source_text), ["direct Error::Cancelled"]);
    }

    #[test]
    fn helpers_resolve_to_the_fns_of_the_callers_impl_first() {
        let source_text = concat!(
            "impl A {\n",
            "fn wrap(e: E) -> ErrorA { ErrorA::Wrapped(e) }\n",
            "fn subject() -> Result<(), ErrorA> {\n",
            "x().map_err(Self::wrap)?;\n",
            "Ok(())\n",
            "}\n",
            "}\n",
            "impl B {\n",
            "fn wrap(e: E) -> ErrorB { ErrorB::Wrapped(e) }\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), ["either x ErrorA::Wrapped"]);
    }

    #[test]
    fn from_conversions_of_the_file_respell_converted_errors() {
        let source_text = concat!(
            "enum DecodeError { Incomplete, Invalid(ProtocolError) }\n",
            "impl From<ProtocolError> for DecodeError {\n",
            "    fn from(error: ProtocolError) -> Self { Self::Invalid(error) }\n",
            "}\n",
            "fn subject() -> Result<(), DecodeError> {\n",
            "    usize::try_from(n).map_err(|_| ProtocolError::Malformed(1))?;\n",
            "    if a { return Err(ProtocolError::Malformed(2).into()); }\n",
            "    if b { return Err(OtherError::Unrelated.into()); }\n",
            "    Err(DecodeError::Incomplete)\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(source_text),
            [
                "either usize::try_from ProtocolError::Malformed|DecodeError::Invalid",
                "direct DecodeError::Invalid|ProtocolError::Malformed",
                "direct OtherError::Unrelated as DecodeError",
                "direct DecodeError::Incomplete",
            ]
        );
        let source_text = concat!(
            "enum InternalError { Creation(#[from] std::io::Error) }\n",
            "fn subject() -> Result<(), InternalError> {\n",
            "    let stdin = child.stdin.take().ok_or_else(|| std::io::Error::Other)?;\n",
            "    let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other(\"x\"))?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(source_text),
            [
                "direct InternalError::Creation|std::io::Error::Other",
                "returned-from std::io::Error::other ?"
            ]
        );
    }

    #[test]
    fn closures_passed_to_a_call_are_unwrapped_beside_its_callee() {
        let source_text = subject(
            &[
                "if a { return INSTANCE.get_or_try_init(Self::init).await; }",
                "if b { return call_with_retry(config, move || async move { c.start(r).await }); }",
                "decode_frame(buffer, |reader| {",
                "    if x { return Err(Error::A.into()); }",
                "    read(reader)?;",
                "    Ok(1)",
                "})",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward get_or_try_init",
                "forward call_with_retry",
                "forward start",
                "forward decode_frame",
                "direct Error::A",
                "forward read",
            ]
        );
        let source_text =
            subject("self.spawn_body(async move { let x = get().ok_or(Error::B)?; Ok(x) }).await");
        assert_eq!(
            obligations_of(&source_text),
            ["forward spawn_body", "direct Error::B"]
        );
    }

    #[test]
    fn callable_parameters_passed_on_leave_the_call_to_its_callee() {
        let source_text = concat!(
            "fn subject<CallType: FnMut() -> Fut>(config: Config, grpc_call: CallType) -> \
             Result<(), Status> {\n",
            "    execute(config, grpc_call).await\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), ["forward execute"]);
    }

    #[test]
    fn arguments_passed_by_name_never_spell_the_call() {
        let source_text = concat!(
            "fn compute() -> Result<u8, Error> {\n",
            "    Ok(1)\n",
            "}\n",
            "fn subject(\n",
            "    fut: impl Future<Output = Result<(), Error>>,\n",
            "    decode: impl FnOnce() -> Result<(), Error>,\n",
            ") -> Result<(), Error> {\n",
            "    run(compute)?;\n",
            "    run(&compute)?;\n",
            "    run(Store::init)?;\n",
            "    run(decode, fut).await?;\n",
            "    self.cell.get_or_try_init(Self::init).await?;\n",
            "    run(compute).context(\"x\")?;\n",
            "    run(compute).map_err(Error::Run)?;\n",
            "    timeout(d, fut).await?;\n",
            "    tokio::task::block_in_place(compute)?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            positioned_obligations_of(source_text),
            [
                "8:17 forward run",
                "9:18 forward run",
                "10:21 forward run",
                "11:27 forward run",
                "12:48 forward get_or_try_init",
                "13:30 forward run in context",
                "14:37 either run Error::Run",
                "15:26 forward timeout",
                "16:41 forward tokio::task::block_in_place",
            ]
        );
        assert_eq!(sites_of(source_text), Vec::<String>::new());
    }

    #[test]
    fn spawned_callable_parameters_are_nested_callees() {
        for (body, expected) in [
            ("let handle = tracker.spawn(body);", &["body"][..]),
            ("let handle = tokio::task::spawn_local(body);", &["body"]),
            ("let handle = tokio::spawn(Box::pin(body));", &["body"]),
            ("let handle = scope.spawn_scoped(s, &body);", &["body"]),
            ("helper(body);", &[]),
            ("let handle = queue.wrap(body);", &[]),
            ("let body = make(); let handle = tracker.spawn(body);", &[]),
        ] {
            let source_text = format!(
                "fn subject(body: impl Future<Output = Result<(), Error>>) -> Result<(), Error> \
                 {{\n{body}\nOk(())\n}}"
            );
            let mut nested_callees: Vec<String> = facts_of(&source_text)
                .nested_callees
                .iter()
                .map(|callee_path| callee_path.path.to_string())
                .collect();
            nested_callees.sort();
            assert_eq!(nested_callees, expected, "`{body}`");
        }
    }

    #[test]
    fn fns_named_to_spawns_adaptors_and_sinks_and_wrapped_parameters_still_forward() {
        let source_text = concat!(
            "fn compute() -> Result<u8, Error> {\n",
            "    Ok(1)\n",
            "}\n",
            "fn parse(x: u8) -> Result<u8, Error> {\n",
            "    Ok(x)\n",
            "}\n",
            "async fn subject(fut: impl Future<Output = Result<(), Error>>) -> Result<(), Error> \
             {\n",
            "    tokio::task::spawn_blocking(compute).await??;\n",
            "    let attempt = || load();\n",
            "    retry(attempt)?;\n",
            "    load().and_then(parse)?;\n",
            "    items.into_iter().map(parse).collect::<Result<Vec<u8>, Error>>()?;\n",
            "    stream.try_for_each(parse).await?;\n",
            "    Box::pin(fut).await\n",
            "}\n",
        );
        assert_eq!(
            positioned_obligations_of(source_text),
            [
                "8:48 forward compute",
                "8:47 direct tokio::task::JoinError",
                "10:19 forward retry",
                "10:19 forward load",
                "11:27 forward load",
                "11:27 forward parse",
                "12:69 forward parse",
                "13:37 forward parse",
                "14:14 forward fut",
            ]
        );
        assert_eq!(sites_of(source_text), Vec::<String>::new());
    }

    #[test]
    fn local_bindings_shadow_same_file_fns() {
        let helpers = concat!(
            "fn wrap(error: io::Error) -> Error {\n",
            "    Error::Wrapped(error)\n",
            "}\n",
            "fn build(id: u64) -> Error {\n",
            "    Error::Built\n",
            "}\n",
            "fn compute() -> Result<u8, Error> {\n",
            "    Ok(1)\n",
            "}\n",
        );
        let unknown_mapper = &["either-unknown load"][..];
        for (params, body, expected) in [
            (
                "",
                "load().map_err(wrap)?;",
                &["either load Error::Wrapped"][..],
            ),
            (
                "",
                "load().map_err(|e| wrap(e))?;",
                &["either load Error::Wrapped"],
            ),
            (
                "",
                "if bad { return Err(build(1)); }",
                &["direct Error::Built"],
            ),
            (
                "",
                "tokio::task::spawn_blocking(compute).await??;",
                &["forward compute", "direct tokio::task::JoinError"],
            ),
            ("wrap: Mapper", "load().map_err(wrap)?;", unknown_mapper),
            (
                "(wrap, _): (Mapper, u8)",
                "load().map_err(wrap)?;",
                unknown_mapper,
            ),
            (
                "",
                "let wrap = mapper(); load().map_err(wrap)?;",
                unknown_mapper,
            ),
            (
                "",
                "for wrap in mappers { load().map_err(wrap)?; }",
                unknown_mapper,
            ),
            (
                "",
                "for wrap in mappers { load().map_err(|e| wrap(e))?; }",
                unknown_mapper,
            ),
            (
                "",
                "if let Some(wrap) = mapper { load().map_err(wrap)?; }",
                unknown_mapper,
            ),
            (
                "",
                "while let Some(wrap) = mappers.next() { load().map_err(wrap)?; }",
                unknown_mapper,
            ),
            (
                "",
                "match mapper { Some(wrap) => load().map_err(wrap)?, None => 0 };",
                unknown_mapper,
            ),
            (
                "",
                "with(|wrap| load().map_err(wrap))?;",
                &["forward with", "either-unknown load"],
            ),
            (
                "",
                "for build in builders { return Err(build(1)); }",
                &["helper-error build ?"],
            ),
            (
                "",
                "for compute in jobs { tokio::task::spawn_blocking(compute).await??; }",
                &["direct tokio::task::JoinError"],
            ),
        ] {
            let source_text = format!(
                "{helpers}async fn subject({params}) -> Result<(), Error> {{\n{body}\nOk(())\n}}"
            );
            assert_eq!(
                obligations_of(&source_text),
                expected,
                "`{params}` `{body}`"
            );
        }
        let source_text = format!(
            "{helpers}async fn subject() -> Result<(), Error> {{\nfor compute in jobs {{ \
             tokio::task::spawn_blocking(compute).await??; }}\nOk(())\n}}"
        );
        assert_eq!(sites_of(&source_text), ["11:66"]);
    }

    #[test]
    fn bindings_shadow_same_file_fns_only_within_their_scope() {
        let wrap = "fn wrap(error: io::Error) -> Error {\n    Error::Wrapped(error)\n}\n";
        for body in [
            "load().map_err(wrap)?;\nlet wrap = mapper();",
            "let wrap = load().map_err(wrap)?;",
            "{\n    let wrap = mapper();\n}\nload().map_err(wrap)?;",
            "for wrap in mappers {}\nload().map_err(wrap)?;",
            "if let Some(wrap) = mapper {}\nload().map_err(wrap)?;",
            "while let Some(wrap) = mappers.next() {}\nload().map_err(wrap)?;",
            "let c = |wrap: Mapper| wrap;\nload().map_err(wrap)?;",
        ] {
            let source_text =
                format!("{wrap}fn subject() -> Result<(), Error> {{\n{body}\nOk(())\n}}");
            assert_eq!(
                obligations_of(&source_text),
                ["either load Error::Wrapped"],
                "`{body}`"
            );
        }
        let source_text = format!(
            "{wrap}fn subject() -> Result<(), Error> {{\nlet wrap = mapper();\n{{\n    \
             load().map_err(wrap)?;\n}}\nOk(())\n}}"
        );
        assert_eq!(obligations_of(&source_text), ["either-unknown load"]);
    }

    #[test]
    fn fns_of_nested_modules_are_out_of_scope_for_unqualified_calls() {
        let wrap = |variant: &str| {
            format!("fn wrap(error: io::Error) -> Error {{\n    Error::{variant}(error)\n}}\n")
        };
        let subject =
            "fn subject() -> Result<(), Error> {\n    load().map_err(wrap)?;\n    Ok(())\n}\n";
        for (source_text, expected) in [
            (
                format!("{}{subject}", wrap("Root")),
                "either load Error::Root",
            ),
            (
                format!("mod inner {{\n{}{subject}}}\n", wrap("Inner")),
                "either load Error::Inner",
            ),
            (
                format!("{}mod inner {{\n{subject}}}\n", wrap("Root")),
                "either load Error::Root",
            ),
            (
                format!(
                    "{}mod inner {{\n{}mod deeper {{\n{subject}}}\n}}\n",
                    wrap("Root"),
                    wrap("Inner")
                ),
                "either load Error::Inner",
            ),
            (
                format!(
                    "{}mod inner {{\n{}{subject}}}\n",
                    wrap("Root"),
                    wrap("Inner")
                ),
                "either load Error::Inner",
            ),
            (
                format!("mod inner {{\n{}}}\n{subject}", wrap("Inner")),
                "either-unknown load",
            ),
            (
                format!(
                    "mod inner {{\n{}}}\nmod other {{\n{subject}}}\n",
                    wrap("Inner")
                ),
                "either-unknown load",
            ),
            (
                format!("{subject}#[cfg(test)]\nmod tests {{\n{}}}\n", wrap("Test")),
                "either-unknown load",
            ),
        ] {
            assert_eq!(obligations_of(&source_text), [expected], "{source_text}");
        }
    }

    #[test]
    fn mapper_targets_are_named_by_their_outermost_variant() {
        let targets_of = |source_text: &str| -> Vec<String> {
            facts_of(source_text)
                .obligations
                .iter()
                .flat_map(|obligation| obligation.kind.errors())
                .map(|error| {
                    error
                        .paths()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("|")
                })
                .collect()
        };
        for (mapper, expected) in [
            ("|_| Error::A", "Error::A"),
            ("|_| Outer::V(Inner::X)", "Outer::V"),
            ("|_| Outer::V(Middle::W(Inner::X))", "Outer::V"),
            ("|_| Outer::V(String::new())", "Outer::V"),
            ("|_| Outer::V(Default::default())", "Outer::V"),
            ("|e| Outer::V(Detail::new(e))", "Outer::V"),
            ("|_| Detail::new(1)", "Detail|Detail::New|Detail::new"),
        ] {
            let source_text = subject(&format!("load().map_err({mapper})?;\nOk(())"));
            assert_eq!(targets_of(&source_text), [expected], "`{mapper}`");
        }
        let converted = concat!(
            "impl From<Outer> for Error {\n",
            "    fn from(error: Outer) -> Self {\n",
            "        Self::Outer(error)\n",
            "    }\n",
            "}\n",
            "fn subject() -> Result<(), Error> {\n",
            "    load().map_err(|_| Outer::V(Inner::X))?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(converted),
            ["either load Outer::V|Error::Outer"]
        );
        assert_eq!(targets_of(converted), ["Outer::V|Error::Outer"]);
    }

    #[test]
    fn iterator_sinks_classify_the_items_their_callables_produce() {
        let source_text = subject(
            &[
                "v.iter().map(|x| foo(x)).collect::<Result<Vec<_>, _>>()?;",
                "o.map(|x| bar(x)).transpose()?;",
                "v.iter().filter(|x| keep(x)).map(|x| qux(x).map_err(|_| \
                 Error::Q)).collect::<Result<Vec<_>, _>>()?;",
                "v.iter().try_for_each(|x| quux(x))?;",
                "v.into_iter().map(corge).collect::<Result<Vec<_>, _>>()?;",
                "futures::future::try_join_all(v.iter().map(|x| self.load(x))).await?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward foo",
                "forward bar",
                "either qux Error::Q",
                "forward quux",
                "forward corge",
                "forward load",
            ]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn let_bound_errors_calls_and_spawned_handles_are_resolved() {
        let source_text = subject(
            "let e = Error::B;\nif y { return Err(e); }\nlet r = foo();\nr?;\nlet h = \
             tokio::spawn(work());\nh.await?;\nlet result = run().await;\nresult",
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "direct Error::B",
                "forward foo",
                "direct tokio::task::JoinError",
                "forward run"
            ]
        );
        let facts = facts_of(&source_text);
        assert_eq!(sites(&facts), Vec::<String>::new());
    }

    #[test]
    fn self_method_helpers_are_helper_errors_of_their_type() {
        let source_text = concat!(
            "impl S {\n",
            "    fn to_error(&self, e: E) -> Error { Error::Wrapped(e) }\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        Err(self.to_error(e))\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), ["helper-error to_error Error"]);
        assert_eq!(sites_of(source_text), Vec::<String>::new());
    }

    #[test]
    fn pass_through_helpers_forward_the_callee_and_return_the_errors_they_build() {
        let helpers = concat!(
            "fn classify(error: Error) -> Error {\n",
            "    let Error::Sql(error) = error else {\n",
            "        return error;\n",
            "    };\n",
            "    if is_too_large(&error) {\n",
            "        return Error::PayloadRejected(error);\n",
            "    }\n",
            "    Error::Sql(error)\n",
            "}\n",
            "fn classify_with(error: Error, row: &Row) -> Error {\n",
            "    if is_too_large(row) {\n",
            "        return Error::PayloadRejected(probe());\n",
            "    }\n",
            "    error\n",
            "}\n",
            "fn classify_alias(error: Error) -> Error {\n",
            "    match error {\n",
            "        Error::Sql(e) if is_too_large(&e) => Error::PayloadRejected(e),\n",
            "        other => other,\n",
            "    }\n",
            "}\n",
        );
        for body in [
            "match insert(row) {\nOk(()) => Ok(()),\nErr(error) => Err(classify(error)),\n}",
            "if let Err(e) = insert(row) {\nreturn Err(classify(e));\n}\nOk(())",
            "insert(row).map_err(classify)",
            "insert(row).map_err(|e| classify_with(e, &row))",
            "insert(row).map_err(classify_alias)",
        ] {
            let source_text = format!("{helpers}{}", subject(body));
            assert_eq!(
                obligations_of(&source_text),
                ["forward insert", "direct Error::PayloadRejected"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let associated = concat!(
            "impl S {\n",
            "    fn classify(error: Error) -> Error {\n",
            "        if is_too_large(&error) {\n",
            "            return Error::PayloadRejected(probe());\n",
            "        }\n",
            "        error\n",
            "    }\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        match insert(row) {\n",
            "            Ok(()) => Ok(()),\n",
            "            Err(e) => Err(Self::classify(e)),\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(associated),
            ["forward insert", "direct Error::PayloadRejected"]
        );
        let mapped = format!(
            "{helpers}{}",
            subject(
                "match insert(row).map_err(Error::Sql) {\nOk(()) => Ok(()),\nErr(e) => \
                 Err(classify(e)),\n}"
            )
        );
        assert_eq!(
            obligations_of(&mapped),
            ["either insert Error::Sql", "direct Error::PayloadRejected"]
        );
    }

    #[test]
    fn helpers_failing_a_pass_through_constraint_are_mappers() {
        let mapper = |helper: &str, call: &str| {
            format!(
                "{helper}\n{}",
                subject(&format!(
                    "match insert(row) {{\nOk(()) => Ok(()),\nErr(e) => Err({call}),\n}}"
                ))
            )
        };
        let invalid_or = |signature: &str, passed: &str| {
            format!(
                "{signature} {{\n    if bad() {{\n        return Error::Invalid;\n    }}\n    \
                 {passed}\n}}"
            )
        };
        let cases = [
            (
                invalid_or("trait Classify { fn classify(e: Error) -> Error", "e\n}"),
                "classify(e)",
                "either-unknown insert",
            ),
            (
                invalid_or(
                    "impl Classify for S { fn classify(e: Error) -> Error",
                    "e\n}",
                ),
                "classify(e)",
                "either-unknown insert",
            ),
            (
                invalid_or("async fn classify(e: Error) -> Error", "e"),
                "classify(e).await",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify<E: Into<Error>>(e: E) -> Error", "e.into()"),
                "classify(e)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify<const N: usize>(e: Error) -> Error", "e"),
                "classify(e)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify(e: sqlx::Error) -> Error", "e.into()"),
                "classify(e)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify(a: Error, b: Error) -> Error", "a"),
                "classify(e, f)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify(e: Box<Error>) -> Box<Error>", "e"),
                "classify(e)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify(e: Error) -> Error", "e.into()"),
                "classify(e)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify(e: Error) -> Error", "other_helper(e)"),
                "classify(e)",
                "forward insert several Error::Invalid+?",
            ),
            (
                invalid_or("fn classify(e: Error) -> Error", "e"),
                "classify(e.into())",
                "forward insert several Error::Invalid+?",
            ),
        ];
        for (helper, call, expected) in cases {
            assert_eq!(
                obligations_of(&mapper(&helper, call)),
                [expected],
                "`{helper}` called as `{call}`"
            );
        }
    }

    #[test]
    fn helpers_rebinding_the_name_of_their_error_parameter_are_mappers() {
        for passed in [
            "let e = Error::Wrapped(Box::new(e));\n    e",
            "let e = other_err();\n    e",
            "let e = Error::Rejected;\n    e",
            "if flag() {\n        let e = convert(e);\n        return e;\n    }\n    e",
            "if let Some(e) = maybe(&e) {\n        return e;\n    }\n    e",
            "match maybe(&e) {\n        Some(e) => return e,\n        None => {}\n    }\n    e",
            "for e in more() {\n        return e;\n    }\n    e",
        ] {
            let source_text = format!(
                "fn classify(e: Error) -> Error {{\n    if bad() {{\n        return \
                 Error::Invalid;\n    }}\n    {passed}\n}}\n{}",
                subject("match insert(row) {\nOk(()) => Ok(()),\nErr(e) => Err(classify(e)),\n}")
            );
            assert_eq!(
                obligations_of(&source_text),
                ["forward insert several Error::Invalid+?"],
                "`{passed}`"
            );
        }
    }

    #[test]
    fn helpers_at_other_locations_or_call_sites_are_mappers() {
        let invalid_or_e = "fn classify(e: Error) -> Error {\n    if bad() {\n        return \
                            Error::Invalid;\n    }\n    e\n}";
        let self_method = concat!(
            "impl S {\n",
            "    fn classify(&self, error: Error) -> Error {\n",
            "        if bad() {\n",
            "            return Error::Invalid;\n",
            "        }\n",
            "        error\n",
            "    }\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        match insert(row) {\n",
            "            Ok(()) => Ok(()),\n",
            "            Err(e) => Err(self.classify(e)),\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(self_method),
            ["forward insert several Error::Invalid+?"]
        );
        let closure = subject(
            "let classify = |e: Error| if bad() { Error::Invalid } else { e };\nmatch insert(row) \
             {\nOk(()) => Ok(()),\nErr(e) => Err(classify(e)),\n}",
        );
        assert_eq!(
            obligations_of(&closure),
            ["forward insert several Error::Invalid+?"]
        );
        let module_qualified = subject("insert(row).map_err(other::classify)");
        assert_eq!(obligations_of(&module_qualified), ["either-unknown insert"]);
        let let_else = format!(
            "{invalid_or_e}\n{}",
            subject("let Err(e) = insert(row) else {\nreturn Ok(());\n};\nErr(classify(e))")
        );
        assert_eq!(
            obligations_of(&let_else),
            ["forward insert several Error::Invalid+?"]
        );
        let converting = concat!(
            "impl S {\n",
            "    fn resolve(&self, error: sqlx::Error) -> Error {\n",
            "        if !missing(&error) {\n",
            "            return error.into();\n",
            "        }\n",
            "        Error::NotFound\n",
            "    }\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        match fetch() {\n",
            "            Ok(()) => Ok(()),\n",
            "            Err(e) => Err(self.resolve(e)),\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(converting),
            ["forward fetch several Error::NotFound+?"]
        );
        let unbound = concat!(
            "impl S {\n",
            "    async fn classify(&self, chunk: &[u8], error: DbError) -> DbError {\n",
            "        if rejected(&error) {\n",
            "            return DbError::PayloadRejected;\n",
            "        }\n",
            "        error\n",
            "    }\n",
            "    async fn subject(&self, e: DbError) -> Result<(), DbError> {\n",
            "        Err(self.classify(chunk, e).await)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(obligations_of(unbound), ["helper-error classify DbError"]);
        assert_eq!(sites_of(unbound), Vec::<String>::new());
    }

    /// # Returns
    ///
    /// A fn named `subject` with the callable parameters `not_found`, which returns an `Inner`, and
    /// `same`, which returns the fn's own `Error`, among others, whose body is `body`.
    fn with_builder_params(body: &str) -> String {
        format!(
            "fn subject(x: Option<u8>, r: Result<u8, E>, reader: R, not_found: impl Fn() -> \
             Inner, same: impl Fn() -> Error) -> Result<(), Error> {{\n{body}\n}}\n"
        )
    }

    #[test]
    fn errors_of_callable_parameters_are_returned_from_them_with_their_type() {
        for (body, expected) in [
            (
                "return Err(not_found());",
                "returned-from not_found (param) Error",
            ),
            ("Err(not_found())", "returned-from not_found (param) Error"),
            (
                "match r { Ok(v) => Ok(v), Err(_) => Err(not_found()) }",
                "returned-from not_found (param) Error",
            ),
            (
                "x.ok_or_else(not_found)",
                "returned-from not_found (param) Error",
            ),
            (
                "let e = not_found();\nErr(e)",
                "returned-from not_found (param) Error",
            ),
            (
                "Err(not_found().await)",
                "returned-from not_found (param) Error",
            ),
            (
                "Err(not_found())?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
            (
                "Err(not_found().into())",
                "returned-from not_found (param) Inner as Error",
            ),
            ("Err(same().into())", "returned-from same (param) Error"),
            (
                "x.ok_or(not_found())?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
            (
                "x.ok_or_else(not_found)?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
            (
                "x.ok_or_else(&not_found)?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
            (
                "x.ok_or_else(|| not_found())?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
            (
                "x.ok_or_else(|| {\nlog();\nnot_found()\n})?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
            (
                "let e = not_found();\nx.ok_or(e.clone())?;\nOk(())",
                "returned-from not_found (param) Inner",
            ),
        ] {
            let source_text = with_builder_params(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let generic = "fn subject<E, F: Fn() -> E>(f: F, x: Option<u8>) -> Result<(), Error> \
                       {\nx.ok_or_else(f)?;\nOk(())\n}\n";
        assert_eq!(obligations_of(generic), ["returned-from f (param) ?"]);
        let asynchronous = "fn subject(not_found: impl AsyncFn() -> Inner) -> Result<(), Error> \
                            {\nErr(not_found().await)?;\nOk(())\n}\n";
        assert_eq!(
            obligations_of(asynchronous),
            ["returned-from not_found (param) Inner"]
        );
        let disagreeing = "fn subject<F: Fn() -> Inner>(f: F, x: Option<u8>) -> Result<(), Error> \
                           where F: Fn() -> Other {\nx.ok_or_else(f)?;\nOk(())\n}\n";
        assert_eq!(obligations_of(disagreeing), ["returned-from f (param) ?"]);
        let agreeing = "fn subject<F: Fn() -> Inner>(f: F, x: Option<u8>) -> Result<(), Error> \
                        where F: Fn() -> Inner {\nx.ok_or_else(f)?;\nOk(())\n}\n";
        assert_eq!(obligations_of(agreeing), ["returned-from f (param) Inner"]);
    }

    #[test]
    fn errors_of_fns_of_other_files_are_returned_from_them() {
        for (body, expected) in [
            (
                "Err(errors::not_found(1))",
                "returned-from errors::not_found Error",
            ),
            ("Err(not_found_fn(1))", "returned-from not_found_fn Error"),
            (
                "Err(Status::internal(\"x\"))",
                "returned-from Status::internal Error",
            ),
            (
                "Err(Status::internal(\"x\").into())",
                "returned-from Status::internal ? as Error",
            ),
            (
                "Err(Error::from(errors::x()))",
                "returned-from errors::x ? as Error",
            ),
            (
                "Err(Box::new(errors::x()))",
                "returned-from errors::x ? as Error",
            ),
            (
                "x.ok_or_else(|| errors::missing(1))?;\nOk(())",
                "returned-from errors::missing ?",
            ),
            (
                "x.ok_or_else(errors::missing)",
                "returned-from errors::missing Error",
            ),
            (
                "let e = Status::internal(\"x\");\nErr(e)",
                "returned-from Status::internal Error",
            ),
            (
                "match r { Ok(v) => Ok(v), Err(e) => Err(Status::internal(e)) }",
                "returned-from Status::internal Error",
            ),
        ] {
            let source_text = with_builder_params(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let self_fn =
            "impl Client {\nfn subject(&self) -> Result<(), Error> {\nErr(Self::closed())\n}\n}\n";
        assert_eq!(
            obligations_of(self_fn),
            ["returned-from Self::closed Error"]
        );
    }

    #[test]
    fn builders_in_unwrapped_and_nested_scopes_take_their_exit() {
        assert_eq!(
            obligations_of(&with_builder_params(
                "run(|| Err(not_found())).map_err(Error::Run)?;\nOk(())"
            )),
            [
                "either run Error::Run",
                "returned-from not_found (param) Inner into Error::Run"
            ]
        );
        assert_eq!(
            obligations_of(&with_builder_params(
                "run(|| Err(errors::x())).context(\"x\")?;\nOk(())"
            )),
            [
                "forward run in context",
                "returned-from errors::x ? into anyhow::Error"
            ]
        );
        for (body, expected) in [
            (
                "run(|| Err(same())).map_err(Error::from)?;\nOk(())",
                ["forward run as Error", "returned-from same (param) Error"],
            ),
            (
                "run(|| Err(not_found())).map_err(Error::from)?;\nOk(())",
                [
                    "forward run as Error",
                    "returned-from not_found (param) Inner as Error",
                ],
            ),
            (
                "run(|| Err(errors::x())).map_err(From::from)?;\nOk(())",
                ["forward run as Error", "returned-from errors::x ? as Error"],
            ),
            (
                "run(|| Err(not_found())).map_err(to_status)?;\nOk(())",
                [
                    "either-unknown run",
                    "returned-from not_found (param) Inner as ?",
                ],
            ),
        ] {
            assert_eq!(
                obligations_of(&with_builder_params(body)),
                expected,
                "`{body}`"
            );
        }
        let facts = facts_of(&with_builder_params(
            "tokio::spawn(async move { Err(not_found()) });\nOk(())",
        ));
        assert_eq!(facts.obligations, []);
        assert_eq!(
            facts
                .nested_builders
                .iter()
                .map(|builder| builder.path.to_string())
                .collect::<Vec<_>>(),
            ["not_found"]
        );
    }

    #[test]
    fn readable_and_local_builders_keep_their_obligations() {
        for (body, expected) in [
            (
                "let not_found = || Error::Missing;\nErr(not_found())",
                "direct Error::Missing",
            ),
            (
                "let f = Status::internal;\nErr(f(\"x\"))",
                "direct Status|Status::Internal|Status::internal",
            ),
            ("Err(reader.corrupt(1))", "helper-error corrupt ?"),
            (
                "r.map_err(|e| Status::internal(e))?;\nOk(())",
                "direct Status|Status::Internal|Status::internal",
            ),
            (
                "let e = Status::internal(\"x\");\nr.map_err(|_| e)?;\nOk(())",
                "direct Status|Status::Internal|Status::internal",
            ),
            (
                "let e = Status::internal(\"x\");\nlet e = Error::A;\nErr(e)",
                "direct Error::A",
            ),
        ] {
            let source_text = with_builder_params(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let reassigned = with_builder_params("let mut e = errors::x();\ne = other;\nErr(e)");
        assert_eq!(obligations_of(&reassigned), Vec::<String>::new());
        assert_eq!(sites_of(&reassigned), ["4:1"]);
        let same_file = "impl Status {\nfn internal(message: &str) -> Self {\nSelf\n}\n}\nfn \
                         subject() -> Result<(), Status> {\nErr(Status::internal(\"x\"))\n}\n";
        assert_eq!(
            obligations_of(same_file),
            ["direct Status|Status::Internal|Status::internal"]
        );
        let module = "mod errors {\npub fn not_found() -> super::Error \
                      {\nsuper::Error::A\n}\n}\nfn subject() -> Result<(), Error> \
                      {\nErr(errors::not_found())\n}\n";
        assert_eq!(
            obligations_of(module),
            ["helper-error errors::not_found Error"]
        );
        let generic = "fn subject<T: New>(x: Option<u8>) -> Result<(), T> {\nx.ok_or_else(|| \
                       T::new())?;\nOk(())\n}\n";
        assert_eq!(obligations_of(generic), Vec::<String>::new());
        assert_eq!(sites_of(generic), ["2:26"]);
    }

    #[test]
    fn unread_builder_bindings_end_with_the_scope_that_shadows_them() {
        for (body, expected) in [
            (
                "let e = errors::x();\nif c {\nlet e = Error::A;\nreturn Err(e);\n}\nErr(e)",
                vec!["direct Error::A", "returned-from errors::x Error"],
            ),
            (
                "let e = errors::x();\nmatch r {\nOk(_) => {}\nErr(e) => return \
                 Err(Error::Wrap(e)),\n}\nErr(e)",
                vec!["direct Error::Wrap", "returned-from errors::x Error"],
            ),
            (
                "let e = errors::x();\nlet f = |e| e;\nErr(e)",
                vec!["returned-from errors::x Error"],
            ),
        ] {
            let source_text = with_builder_params(body);
            assert_eq!(obligations_of(&source_text), expected, "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn error_building_helpers_follow_the_location_signature_and_body_rules() {
        let builder = "fn invalid(path: &Path) -> Error {\n    if absolute(path) {\n        \
                       return Error::Absolute;\n    }\n    \
                       Error::Invalid(path.display().to_string())\n}\n";
        for body in [
            "if bad(p) {\nreturn Err(invalid(p));\n}\nOk(())",
            "lookup(p).ok_or_else(|| invalid(p))?;\nOk(())",
            "lookup(p).ok_or(invalid(p))?;\nOk(())",
        ] {
            let source_text = format!("{builder}{}", subject(body));
            assert_eq!(
                obligations_of(&source_text),
                ["direct Error::Invalid", "direct Error::Absolute"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let violations = [
            (
                "async fn invalid(path: &Path) -> Error { Error::Invalid }",
                "Err(invalid(p).await)",
                "helper-error invalid Error",
            ),
            (
                "trait Build { fn invalid(path: &Path) -> Error { Error::Invalid } }",
                "Err(invalid(p))",
                "returned-from invalid Error",
            ),
            (
                "fn invalid<E: From<String>>(path: &Path) -> E { E::from(path.to_string()) }",
                "Err(invalid(p))",
                "helper-error invalid ?",
            ),
            (
                "fn invalid(path: &Path) -> Error { make(path) }",
                "Err(invalid(p))",
                "helper-error invalid Error",
            ),
            (
                "fn wrap(error: Error) -> Error { error }",
                "Err(wrap(p))",
                "helper-error wrap Error",
            ),
            (
                "fn invalid(path: &Path) -> Error { make(path) }",
                "lookup(p).ok_or_else(|| invalid(p))",
                "helper-error invalid Error",
            ),
            (
                "",
                "Err(errors::build(p))",
                "returned-from errors::build Error",
            ),
        ];
        for (helper, body, expected) in violations {
            let source_text =
                format!("{helper}\nfn subject(p: &Path) -> Result<(), Error> {{\n{body}\n}}\n");
            assert_eq!(obligations_of(&source_text), [expected], "`{helper}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{helper}`");
        }
        let self_method = concat!(
            "impl S {\n",
            "    fn invalid(&self, path: &Path) -> Error { Error::Invalid }\n",
            "    fn subject(&self, p: &Path) -> Result<(), Error> {\n",
            "        Err(self.invalid(p))\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(obligations_of(self_method), ["helper-error invalid Error"]);
        let associated = concat!(
            "impl S {\n",
            "    fn invalid(path: &Path) -> Error { Error::Invalid }\n",
            "    fn subject(&self, p: &Path) -> Result<(), Error> {\n",
            "        Err(Self::invalid(p))\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(obligations_of(associated), ["direct Error::Invalid"]);
    }

    #[test]
    fn query_builders_qualify_their_methods() {
        let source_text = subject(
            &[
                "sqlx::query_as::<_, Row>(&sql).bind(x).fetch_all(&pool).await?;",
                "let mut query = sqlx::query_scalar(&sql);",
                "query = query.bind(a);",
                "query.fetch_one(&pool).await?;",
                "client.query(&sql).fetch_one()?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward QueryAs::fetch_all|bind",
                "forward QueryScalar::fetch_one",
                "forward fetch_one|query",
            ]
        );
    }

    #[test]
    fn chain_root_calls_are_not_alternative_spellings() {
        let source_text = subject("SpiderClient::builder(endpoint).connect().await?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward connect"]);
    }

    #[test]
    fn catch_all_arms_that_apply_question_marks_forward_the_scrutinee() {
        let source_text = subject(
            "let state = match self.succeed().await {\nErr(rejection @ Error::Rejected { .. }) => \
             return Ok(()),\nresult => result?,\n};\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["forward succeed"]);
    }

    #[test]
    fn calls_whose_errors_leave_nested_scopes_are_nested_callees() {
        let source_text = subject(
            "let f = async { this.register().await?; Ok(()) };\nlet g = || \
             Self::insert(x);\nOk(())",
        );
        let facts = facts_of(&source_text);
        assert_eq!(facts.obligations, []);
        for nested_callee in ["register", "Self::insert"] {
            let path = SymbolPath::parse(nested_callee).expect("valid path");
            assert!(nested_paths(&facts).contains(&path), "`{nested_callee}`");
        }
    }

    #[test]
    fn for_loops_mention_the_iterator_methods_they_call() {
        let facts = facts_of(&subject("for line in reader.lines() {}\nOk(())"));
        let next = SymbolPath::parse("next").expect("valid path");
        assert!(facts.mentions.contains(&next));
    }

    #[test]
    fn impl_future_fns_are_scanned_through_their_async_tail() {
        let source_text = concat!(
            "fn subject() -> impl Future<Output = Result<(), Error>> {\n",
            "    async move { foo()?; bar()?; Ok(()) }\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), ["forward foo", "forward bar"]);
    }

    #[test]
    fn unparsable_macros_with_a_postfix_question_mark_are_opaque_sources() {
        let facts = facts_of(&subject(
            "sqlx::query!(SELECT x FROM t WHERE id = load()?);\nOk(())",
        ));
        assert_eq!(sites(&facts), ["2:47"]);
        let facts = facts_of(&subject("tracing::info!(id = ?id, %name, \"x\");\nOk(())"));
        assert_eq!(sites(&facts), Vec::<String>::new());
        let facts = facts_of(&subject(
            "let t = quote::quote! { let v = #f(input)?; #x? };\nOk(())",
        ));
        assert_eq!(sites(&facts), Vec::<String>::new());
        let facts = facts_of(&subject("m! { impl ?Sized for X {} }\nOk(())"));
        assert_eq!(sites(&facts), Vec::<String>::new());
    }

    #[test]
    fn same_name_self_calls_in_trait_impls_depend_on_the_inherent_fns_of_the_file() {
        let trait_impl_text = concat!(
            "impl Trait for S {\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        Self::subject(self)?;\n",
            "        S::subject(self)?;\n",
            "        self.subject()?;\n",
            "        Trait::subject(self)?;\n",
            "        <Self as Trait>::subject(self)?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        let trait_impl = |inherent: &str| format!("{inherent}{trait_impl_text}");
        let nested_callees_of = |source_text: &str| {
            let mut nested_callees: Vec<String> = facts_of(source_text)
                .nested_callees
                .iter()
                .map(|callee_path| callee_path.path.to_string())
                .collect();
            nested_callees.sort();
            nested_callees.dedup();
            nested_callees
        };
        for inherent in ["", "impl Other { fn subject(&self) {} }\n"] {
            assert_eq!(obligations_of(&trait_impl(inherent)), Vec::<String>::new());
            assert_eq!(
                nested_callees_of(&trait_impl(inherent)),
                ["S::subject", "Self::subject"]
            );
        }
        assert_eq!(
            obligations_of(&trait_impl("impl S { fn subject(&self) {} }\n")),
            [
                "forward Self::subject",
                "forward S::subject",
                "forward subject"
            ]
        );
        assert_eq!(
            obligations_of(&trait_impl("impl Other for S { fn subject(&self) {} }\n")),
            Vec::<String>::new()
        );

        let blanket_impl = concat!(
            "impl<T: Inner> Trait for T {\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        Self::subject(self)?;\n",
            "        self.subject()?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(obligations_of(blanket_impl), Vec::<String>::new());
        assert_eq!(nested_callees_of(blanket_impl), Vec::<String>::new());
    }

    #[test]
    fn let_closures_called_by_name_map_errors_with_their_own_adaptors() {
        let source_text = subject(
            &[
                "let a = |k| load(k).context(\"c\");",
                "a(1)?;",
                "let b = |k| fetch(k).with_context(|| \"c\");",
                "b(1)?;",
                "let c = |k| read(k).map_err(Error::Wrap);",
                "c(1)?;",
                "let d = |k| open(k).inspect_err(|_| ()).map_err(Into::into);",
                "d(1)?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward load in context",
                "forward fetch in context",
                "either read Error::Wrap",
                "forward open as Error"
            ]
        );
        let source_text = subject(
            "let a = |k| load(k).context(\"c\");\na(1).map_err(Error::Wrap)?;\nlet b = |k| \
             read(k).map_err(Error::Wrap);\nb(1).context(\"c\")?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["either load Error::Wrap", "forward read in context"]
        );
    }

    #[test]
    fn closures_passed_to_a_call_keep_their_own_error_adaptors() {
        let source_text = subject("call_with_retry(cfg, || start(r).context(\"c\"))?;\nOk(())");
        assert_eq!(
            obligations_of(&source_text),
            ["forward call_with_retry", "forward start in context"]
        );
        let converted = subject("retry(|| read(p).map_err(Error::from))?;\nOk(())");
        assert_eq!(
            obligations_of(&converted),
            ["forward retry", "forward read as Error"]
        );
        let async_context =
            subject("retry(async { read(p).await.context(\"c\") }).await?;\nOk(())");
        assert_eq!(
            obligations_of(&async_context),
            ["forward retry", "forward read in context"]
        );
        let outer = subject("retry(|| read(p).context(\"c\")).map_err(Outer::Retry)?;\nOk(())");
        assert_eq!(
            obligations_of(&outer),
            ["either retry Outer::Retry", "either read Outer::Retry"]
        );
    }

    #[test]
    fn call_bindings_name_the_callee_under_error_adaptors() {
        let source_text = subject("let r = foo().context(\"c\");\nr?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward foo in context"]);
        let facts = facts_of(&subject("let r = x.map_err(Error::Wrap);\nr?;\nOk(())"));
        assert_eq!(facts.obligations, []);
        assert_eq!(sites(&facts), ["3:2"]);
    }

    #[test]
    fn in_place_closures_leave_the_fn_with_the_call() {
        let source_text = subject(
            &[
                "std::thread::scope(|scope| {",
                "    let child = spawn_child().context(\"c\")?;",
                "    drop(child);",
                "    let result: anyhow::Result<()> = pending;",
                "    result.context(\"r\")",
                "})",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            ["forward spawn_child in context"]
        );
        assert_eq!(sites_of(&source_text), ["6:5"]);

        let source_text = subject("tokio::task::block_in_place(|| { load()?; store() })");
        assert_eq!(
            obligations_of(&source_text),
            ["forward load", "forward store"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());

        let source_text = subject("std::thread::scope(|s| { a()?; b() })?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward a", "forward b"]);

        let source_text = subject("let r = std::thread::scope(|_| load());\nr?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward load"]);

        let source_text = subject(
            "std::thread::scope(|_| {\nif x { return Err(Error::A); }\nanyhow::ensure!(y, \
             \"z\");\nload()\n})",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["direct Error::A", "direct anyhow::Error", "forward load"]
        );
    }

    #[test]
    fn in_place_closure_returns_convert_at_the_call_site() {
        let source_text = concat!(
            "enum Outer { Inner(Inner) }\n",
            "impl From<Inner> for Outer {\n",
            "    fn from(inner: Inner) -> Self { Self::Inner(inner) }\n",
            "}\n",
            "fn subject() -> Result<(), Outer> {\n",
            "    std::thread::scope(|_| -> Result<(), Inner> {\n",
            "        if x { return Err(Inner::A); }\n",
            "        Ok(())\n",
            "    })?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(source_text),
            ["direct Outer::Inner|Inner::A"]
        );
    }

    #[test]
    fn in_place_closure_match_arms_convert_at_the_call_site() {
        let conversion = concat!(
            "enum Outer { Inner(Inner) }\n",
            "impl From<Inner> for Outer {\n",
            "    fn from(inner: Inner) -> Self { Self::Inner(inner) }\n",
            "}\n",
            "fn classify(error: Inner) -> Inner { log(&error); error }\n",
        );
        for (body, expected) in [
            (
                concat!(
                    "    std::thread::scope(|_| -> Result<(), Inner> {\n",
                    "        match load() {\n",
                    "            Ok(()) => Ok(()),\n",
                    "            Err(error) => Err(Inner::Wrap(error)),\n",
                    "        }\n",
                    "    })?;\n",
                ),
                vec!["either load Inner::Wrap|Outer::Inner"],
            ),
            (
                concat!(
                    "    (|| -> Result<(), Inner> {\n",
                    "        if let Err(error) = load() { return Err(Inner::Wrap(error)); }\n",
                    "        Ok(())\n",
                    "    })()?;\n",
                ),
                vec!["either load Inner::Wrap|Outer::Inner"],
            ),
            (
                concat!(
                    "    std::thread::scope(|_| -> Result<(), Inner> {\n",
                    "        match retry(|| Err(Inner::A)) {\n",
                    "            Ok(()) => Ok(()),\n",
                    "            Err(error) => Err(error),\n",
                    "        }\n",
                    "    })?;\n",
                ),
                vec!["forward retry", "direct Outer::Inner|Inner::A"],
            ),
            (
                concat!(
                    "    std::thread::scope(|_| -> Result<(), Inner> {\n",
                    "        match retry(|| Err(Inner::A)) {\n",
                    "            Ok(()) => Ok(()),\n",
                    "            Err(error) => Err(classify(error)),\n",
                    "        }\n",
                    "    })?;\n",
                ),
                vec!["forward retry", "direct Outer::Inner|Inner::A"],
            ),
        ] {
            let source_text =
                format!("{conversion}fn subject() -> Result<(), Outer> {{\n{body}    Ok(())\n}}\n");
            assert_eq!(
                obligations_of(&source_text),
                expected,
                "obligations of `{body}`"
            );
        }
    }

    #[test]
    fn closures_called_on_the_spot_leave_the_fn_only_from_a_return_position() {
        let source_text = subject("(|| { load()?; store() })()");
        assert_eq!(
            obligations_of(&source_text),
            ["forward load", "forward store"]
        );

        let source_text = subject(
            "let r = (|| { store()?; Ok::<(), Error>(()) })();\nif let Err(e) = r { warn(e); \
             }\nload()?;\nOk(())",
        );
        let facts = facts_of(&source_text);
        assert_eq!(obligations_of(&source_text), ["forward load"]);
        let store = SymbolPath::parse("store").expect("valid path");
        assert!(nested_paths(&facts).contains(&store));
        assert_eq!(sites(&facts), Vec::<String>::new());

        let source_text = subject("let r = (|| load())();\nr?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward load"]);
    }

    #[test]
    fn in_place_closure_parameters_shadow_outer_bindings() {
        for body in [
            "let r = load();\ndrop(r);\n(|r: Result<(), Error>| { r?; Ok(()) })(store())",
            "let s = load();\ndrop(s);\nstd::thread::scope(|s| { s?; store() })",
        ] {
            let obligations = obligations_of(&subject(body));
            assert!(
                !obligations.contains(&"forward load".to_owned()),
                "obligations of `{body}`: {obligations:?}"
            );
        }

        let source_text =
            subject("let r = load();\n(|r: Result<(), Error>| { r?; Ok(()) })(store())?;\nr");
        assert_eq!(obligations_of(&source_text), ["forward load"]);
    }

    #[test]
    fn async_closures_called_on_the_spot_stay_nested() {
        for body in [
            "(async || { load().await?; Ok(()) })().await?;\nOk(())",
            "(|| async { load().await?; Ok(()) })().await?;\nOk(())",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(facts.obligations, [], "obligations of `{body}`");
            assert_eq!(sites(&facts), ["2:45"], "sites of `{body}`");
            let load = SymbolPath::parse("load").expect("valid path");
            assert!(
                nested_paths(&facts).contains(&load),
                "nested `load` of `{body}`"
            );
        }
    }

    #[test]
    fn closures_run_elsewhere_stay_nested() {
        let source_text = subject(
            &[
                "let h = std::thread::spawn(move || { store()?; Ok::<(), Error>(()) });",
                "tokio::spawn(async move { flush().await?; Ok::<(), Error>(()) });",
                "std::thread::scope(|scope| { scope.spawn(|| send()); load() })",
            ]
            .join("\n"),
        );
        let facts = facts_of(&source_text);
        assert_eq!(obligations_of(&source_text), ["forward load"]);
        for nested_callee in ["store", "flush", "send"] {
            let path = SymbolPath::parse(nested_callee).expect("valid path");
            assert!(nested_paths(&facts).contains(&path), "`{nested_callee}`");
        }
    }

    #[test]
    fn method_forms_and_other_arguments_unwrap_closures_as_passed_to_a_call() {
        let source_text = subject(
            &[
                "pool.scope(|s| { a()?; b() })?;",
                "span.in_scope(|| { c()?; d() })?;",
                "metrics::scope(\"name\", || { e()?; f() })?;",
                "let body = |_| g();",
                "std::thread::scope(body)?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        let facts = facts_of(&source_text);
        assert_eq!(
            obligations_of(&source_text),
            [
                "forward scope",
                "forward a",
                "forward b",
                "forward in_scope",
                "forward c",
                "forward d",
                "forward metrics::scope",
                "forward e",
                "forward f",
                "forward std::thread::scope",
                "forward g",
            ]
        );
        for nested_callee in ["a", "c", "e"] {
            let path = SymbolPath::parse(nested_callee).expect("valid path");
            assert!(nested_paths(&facts).contains(&path), "`{nested_callee}`");
        }
    }

    #[test]
    fn in_place_calls_under_error_adaptors_keep_their_question_marks_nested() {
        let source_text = subject(
            "std::thread::scope(|_| { a()?; b() }).context(\"c\")?;\n(|| { c()?; Ok(()) \
             })().context(\"d\")?;\nOk(())",
        );
        let facts = facts_of(&source_text);
        assert_eq!(obligations_of(&source_text), ["forward b in context"]);
        assert_eq!(sites(&facts), ["3:37"]);
        for nested_callee in ["a", "c"] {
            let path = SymbolPath::parse(nested_callee).expect("valid path");
            assert!(nested_paths(&facts).contains(&path), "`{nested_callee}`");
        }
    }

    #[test]
    fn possibly_recursive_self_calls_compose_with_error_adaptors_and_in_place_closures() {
        let trait_impl = |body: &str| {
            format!(
                "impl Trait for S {{\n    fn subject(&self) -> Result<(), Error> {{\n{body}\n    \
                 }}\n}}\n"
            )
        };
        let self_subject = SymbolPath::parse("Self::subject").expect("valid path");
        for body in [
            "self.subject().map_err(Into::into)?;\nOk(())",
            "Self::subject(self).inspect_err(report)",
            "std::thread::scope(|_| self.subject())",
            "tokio::task::block_in_place(|| { Self::subject(self)?; Ok(()) })",
            "let r = std::thread::scope(|_| Self::subject(self));\nr",
            "(|| self.subject())()?;\nOk(())",
        ] {
            let source_text = trait_impl(body);
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                nested_paths(&facts_of(&source_text)),
                HashSet::from([self_subject.clone()]),
                "`{body}`"
            );
        }
        for (body, obligation) in [
            (
                "Self::subject(self).context(\"c\")",
                "forward Self::subject in context",
            ),
            (
                "self.subject().map_err(Error::Wrap)",
                "either Self::subject Error::Wrap",
            ),
            (
                "let r = self.subject().context(\"c\");\nr?;\nOk(())",
                "forward Self::subject in context",
            ),
            (
                "std::thread::scope(|_| self.subject().with_context(|| \"c\"))",
                "forward Self::subject in context",
            ),
            (
                "let f = || Self::subject(self).with_context(|| \"c\");\nf()",
                "forward Self::subject in context",
            ),
        ] {
            assert_eq!(obligations_of(&trait_impl(body)), [obligation], "`{body}`");
        }
    }

    #[test]
    fn let_closures_contribute_only_from_calls_in_a_return_position() {
        let handled_closure = [
            "let inner = |x: u32| -> anyhow::Result<()> { load(x)?; store(x) };",
            "if inner(1).is_err() { tracing::warn!(\"first attempt failed\"); }",
        ];
        let source_text =
            |tail: &[&str]| subject(&[&handled_closure[..], tail].concat().join("\n"));
        assert_eq!(
            obligations_of(&source_text(&["inner(2)?;", "other()"])),
            ["forward load", "forward store", "forward other"]
        );
        assert_eq!(
            obligations_of(&source_text(&["other()"])),
            ["forward other"]
        );
    }

    #[test]
    fn let_closures_called_in_a_return_position_run_at_the_call() {
        let inner = "let inner = |x: u32| -> Result<(), Error> { load(x)?; store(x) };\n";
        for call in [
            "inner(1)?;\nOk(())",
            "inner(1)",
            "if a { return inner(1); }\nOk(())",
            "{ inner(1) }",
            "if a { inner(1) } else { Ok(()) }",
            "match a { 0 => inner(1), _ => Ok(()) }",
            "inner(1).await?;\nOk(())",
            "inner(1).into()",
            "tokio::select! {\n_ = tick() => inner(1)?,\n}\nOk(())",
        ] {
            assert_eq!(
                obligations_of(&subject(&format!("{inner}{call}"))),
                ["forward load", "forward store"],
                "`{call}`"
            );
        }
        let source_text = subject(
            &[
                "let inner = |x: u32| -> anyhow::Result<()> {",
                "    if x == 0 { return Err(Error::A); }",
                "    anyhow::ensure!(x < 9, \"too big\");",
                "    if x == 5 { anyhow::bail!(\"five\"); }",
                "    load(x)",
                "};",
                "inner(1)?;",
                "Ok(())",
            ]
            .join("\n"),
        );
        assert_eq!(
            obligations_of(&source_text),
            [
                "direct Error::A",
                "direct anyhow::Error",
                "direct anyhow::Error",
                "forward load"
            ]
        );
    }

    #[test]
    fn let_closure_obligations_are_anchored_at_the_call() {
        let inner = "let inner = |x: u32| {\nif x == 0 { return Err(Error::A); }\nload(x)\n};\n";
        assert_eq!(
            positioned_obligations_of(&subject(&format!("{inner}inner(1)?;\nOk(())"))),
            ["6:9 direct Error::A", "6:9 forward load"]
        );
        assert_eq!(
            positioned_obligations_of(&subject(&format!("{inner}inner(1)"))),
            ["6:1 direct Error::A", "6:1 forward load"]
        );
        assert_eq!(
            positioned_obligations_of(&subject(&format!("{inner}return inner(1);"))),
            ["6:8 direct Error::A", "6:8 forward load"]
        );
        let run_nested = [
            "let outer = |x: u32| -> anyhow::Result<()> {",
            "    let inner = |y: u32| -> anyhow::Result<()> {",
            "        load(y)?;",
            "        store(y)",
            "    };",
            "    inner(x)?;",
            "    Ok(())",
            "};",
            "outer(1)?;",
            "other()",
        ]
        .join("\n");
        assert_eq!(
            positioned_obligations_of(&subject(&run_nested)),
            [
                "10:9 forward load",
                "10:9 forward store",
                "11:1 forward other"
            ]
        );
    }

    #[test]
    fn let_closure_returns_convert_at_the_call_site() {
        let source_text = |call: &str| {
            format!(
                "enum Outer {{ Inner(Inner) }}\nimpl From<Inner> for Outer {{\n    fn from(inner: \
                 Inner) -> Self {{ Self::Inner(inner) }}\n}}\nfn subject() -> Result<(), Outer> \
                 {{\n    let inner = |x: u32| -> Result<(), Inner> {{\n        if x == 0 {{ \
                 return Err(Inner::A); }}\n        Ok(())\n    }};\n{call}\n}}\n"
            )
        };
        assert_eq!(
            obligations_of(&source_text("    inner(1)?;\n    Ok(())")),
            ["direct Outer::Inner|Inner::A"]
        );
        assert_eq!(
            obligations_of(&source_text("    inner(1)")),
            ["direct Inner::A"]
        );
    }

    #[test]
    fn let_closure_parameters_shadow_outer_bindings() {
        let source_text = subject(
            "let r = load();\ndrop(r);\nlet inner = |r: Result<(), Error>| { r?; Ok(()) \
             };\ninner(store())",
        );
        assert_eq!(obligations_of(&source_text), Vec::<String>::new());
        assert_eq!(sites_of(&source_text), ["4:39"]);
        let source_text = subject(
            "let r = load();\nlet inner = |r: Result<(), Error>| { r?; Ok(()) \
             };\ninner(store())?;\nr",
        );
        assert_eq!(obligations_of(&source_text), ["forward load"]);
    }

    #[test]
    fn let_closures_unwrap_recursively() {
        let inner = "let inner = |x: u32| { value?; load(x) };\n";
        for (call, expected) in [
            (
                "let outer = || { (|| inner(1))()?; Ok(()) };\nouter()?;\nOk(())",
                vec!["forward load"],
            ),
            (
                "std::thread::scope(|_| inner(1))?;\nOk(())",
                vec!["forward load"],
            ),
            (
                "retry(|| inner(1))?;\nOk(())",
                vec!["forward retry", "forward load"],
            ),
            (
                "retry(|| inner(1)).map_err(Error::R)?;\nOk(())",
                vec!["either retry Error::R", "either load Error::R"],
            ),
            (
                "tokio::spawn(async move { inner(1) }).await??;\nOk(())",
                vec!["forward load", "direct tokio::task::JoinError"],
            ),
        ] {
            let source_text = subject(&format!("{inner}{call}"));
            assert_eq!(obligations_of(&source_text), expected, "`{call}`");
            assert_eq!(sites_of(&source_text), ["2:29"], "`{call}`");
        }
        let inner_ending_ok = "let inner = |x: u32| { value?; load(x)?; Ok(()) };\n";
        for (call, expected) in [
            (
                "let outer = || { inner(1)?; Ok(()) };\nouter()?;\nOk(())",
                vec!["forward load"],
            ),
            (
                "std::thread::scope(|_| { inner(1)?; Ok(()) })?;\nOk(())",
                vec!["forward load"],
            ),
            (
                "retry(|| { inner(1)?; Ok(()) })?;\nOk(())",
                vec!["forward retry", "forward load"],
            ),
        ] {
            let source_text = subject(&format!("{inner_ending_ok}{call}"));
            assert_eq!(obligations_of(&source_text), expected, "`{call}`");
            assert_eq!(sites_of(&source_text), ["2:29"], "`{call}`");
        }
        let handled = subject(
            "let outer = || {\n    let inner = || { value?; load() };\n    inner().ok();\n    \
             store()\n};\nouter()?;\nOk(())",
        );
        let facts = facts_of(&handled);
        assert_eq!(obligations_of(&handled), ["forward store"]);
        assert_eq!(sites(&facts), ["3:27 Closure"]);
        assert!(nested_paths(&facts).contains(&SymbolPath::parse("load").expect("valid path")));
    }

    #[test]
    fn let_closures_called_several_times_contribute_once_at_the_first_call() {
        let inner = "let inner = |x: u32| { load(x)?; store(x) };\n";
        assert_eq!(
            positioned_obligations_of(&subject(&format!(
                "{inner}inner(1)?;\nif a {{ inner(2)?; }}\ninner(3)?;\nOk(())"
            ))),
            ["3:9 forward load", "3:9 forward store"]
        );
        assert_eq!(
            positioned_obligations_of(&subject(&format!(
                "{inner}inner(1)?;\nretry(|| \
                 inner(2)).map_err(Error::R)?;\ninner(3).map_err(Error::R)?;\nOk(())"
            ))),
            [
                "3:9 forward load",
                "3:9 forward store",
                "4:37 either retry Error::R",
                "4:37 either load Error::R",
                "4:37 either store Error::R",
                "5:27 either store Error::R"
            ]
        );
        assert_eq!(
            positioned_obligations_of(&subject(&format!(
                "{inner}match a {{\n    0 => inner(1),\n    _ => return inner(2),\n}}"
            ))),
            ["5:17 forward load", "5:17 forward store"]
        );
        assert_eq!(
            obligations_of(&subject(&format!(
                "{inner}if a {{ return inner(1); }}\nmatch inner(2) {{\n    Ok(()) => Ok(()),\n    \
                 Err(e) => return Err(e.into()),\n}}"
            ))),
            [
                "forward load",
                "forward store",
                "forward load as Error",
                "forward store as Error"
            ]
        );
        let direct = "let inner = |x: u32| { if x == 0 { return Err(Error::A); } Ok(()) };\n";
        assert_eq!(
            positioned_obligations_of(&subject(&format!("{direct}inner(1)?;\nreturn inner(2);"))),
            ["3:9 direct Error::A", "4:8 direct Error::A"]
        );
    }

    #[test]
    fn shadowed_let_closures_terminate() {
        let earlier = "let f = || load();\nlet f = || { f()?; store() };\n";
        assert_eq!(
            obligations_of(&subject(&format!("{earlier}f()?;\nOk(())"))),
            ["forward store", "forward store"]
        );
        assert_eq!(
            obligations_of(&subject(&format!("{earlier}retry(f)?;\nOk(())"))),
            ["forward retry", "forward store", "forward store"]
        );
        assert_eq!(
            obligations_of(&subject(
                "let f = || load();\nlet f = || { retry(f)?; store() };\nf()?;\nOk(())"
            )),
            ["forward retry", "forward store"]
        );
    }

    #[test]
    fn let_closures_under_adaptors_or_handled_keep_their_sites_nested() {
        let inner = "let inner = |x: u32| { value?; load(x)?; store(x) };\n";
        for (call, expected) in [
            (
                "inner(1).context(\"c\")?;\nOk(())",
                vec!["forward store in context"],
            ),
            (
                "inner(1).map_err(Error::W)?;\nOk(())",
                vec!["either store Error::W"],
            ),
            ("if inner(1).is_err() { warn(); }\nOk(())", vec![]),
            (
                "let r = inner(1);\nif let Err(e) = r { warn(e); }\nOk(())",
                vec![],
            ),
            (
                "let r = inner(1);\nr.context(\"c\")?;\nOk(())",
                vec!["forward store in context"],
            ),
            (
                "let r = inner(1);\nreturn r.with_context(|| \"c\");",
                vec!["forward store in context"],
            ),
            (
                "let r = inner(1);\nr.map(drop).context(\"c\")",
                vec!["forward store in context"],
            ),
            (
                "let r = inner(1);\nr.context(\"c\").map(drop)?;\nOk(())",
                vec!["forward store in context"],
            ),
            (
                "let r = inner(1);\nmatch r {\n    Ok(()) => Ok(()),\n    Err(e) => return \
                 Err(e),\n}",
                vec!["forward store"],
            ),
            (
                "let r = inner(1);\nif let Err(e) = r { warn(e); }\nlet r = other();\nr",
                vec!["forward other"],
            ),
            (
                "let r = inner(1);\n{ let r = other(); r?; }\nif let Err(e) = r { warn(e); \
                 }\nOk(())",
                vec!["forward other"],
            ),
        ] {
            let source_text = subject(&format!("{inner}{call}"));
            let facts = facts_of(&source_text);
            assert_eq!(obligations_of(&source_text), expected, "`{call}`");
            assert_eq!(sites(&facts), ["2:29 Closure"], "`{call}`");
            assert!(
                nested_paths(&facts).contains(&SymbolPath::parse("load").expect("valid path")),
                "`{call}`"
            );
        }
        for (call, expected_sites) in [
            (
                "let r = inner(1);\nlet r = r.context(\"c\");\nr?;\nOk(())",
                ["2:29 Closure", "5:2"],
            ),
            (
                "let r = inner(1);\nif r.is_err() { warn(); }\nif let Ok(r) = other() { r?; \
                 }\nOk(())",
                ["2:29 Closure", "5:27"],
            ),
            (
                "let r = inner(1);\nif r.is_err() { warn(); }\nfor r in rs { r?; }\nOk(())",
                ["2:29 Closure", "5:16"],
            ),
            (
                "let r = inner(1);\nif r.is_err() { warn(); }\nwhile let Some(r) = next() { r?; \
                 }\nOk(())",
                ["2:29 Closure", "5:31"],
            ),
            (
                "let r = inner(1);\nif r.is_err() { warn(); }\nmatch a {\n    Some(r) => { r?; \
                 }\n    None => {}\n}\nOk(())",
                ["2:29 Closure", "6:19"],
            ),
        ] {
            let source_text = subject(&format!("{inner}{call}"));
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "`{call}`"
            );
            assert_eq!(sites_of(&source_text), expected_sites, "`{call}`");
        }
    }

    #[test]
    fn match_forwarded_let_closures_map_like_in_place_closures() {
        for (closure, call) in [
            ("let inner = || { load()?; store() };\n", "inner()"),
            ("", "(|| { load()?; store() })()"),
        ] {
            for (passed, expected) in [
                ("Err(e)", vec!["forward load", "forward store"]),
                (
                    "Err(e.into())",
                    vec!["forward load as Error", "forward store as Error"],
                ),
                ("Err(Error::W(e))", vec!["either store Error::W"]),
            ] {
                let body = format!(
                    "{closure}match {call} {{\n    Ok(()) => Ok(()),\n    Err(e) => return \
                     {passed},\n}}"
                );
                assert_eq!(
                    obligations_of(&subject(&body)),
                    expected,
                    "`{call}` passing `{passed}`"
                );
            }
            let if_let = format!("{closure}if let Err(e) = {call} {{ return Err(e); }}\nOk(())");
            assert_eq!(
                obligations_of(&subject(&if_let)),
                ["forward load", "forward store"],
                "`{call}` passed on by `if let`"
            );
        }
    }

    #[test]
    fn let_bound_calls_of_let_closures_run_where_their_value_leaves() {
        let inner = "let inner = |x: u32| { value?; load(x) };\n";
        for (exit, expected) in [
            ("r?;\nOk(())", "4:2 forward load"),
            ("r", "3:9 forward load"),
            ("return r;", "3:9 forward load"),
            ("let r = r?;\nOk(r)", "4:10 forward load"),
            ("let r = r.map(drop);\nr?;\nOk(())", "5:2 forward load"),
            ("let r = r;\nr", "3:9 forward load"),
            (
                "if let Some(r) = a { drop(r); } else { r?; }\nOk(())",
                "4:41 forward load",
            ),
        ] {
            let source_text = subject(&format!("{inner}let r = inner(1);\n{exit}"));
            assert_eq!(
                positioned_obligations_of(&source_text),
                [expected],
                "`{exit}`"
            );
            assert_eq!(sites_of(&source_text), ["2:29"], "`{exit}`");
        }
    }

    #[test]
    fn async_and_option_let_closures_and_closures_run_elsewhere_keep_their_behavior() {
        for body in [
            "let inner = async || { load().await?; store().await };\ninner().await?;\nOk(())",
            "let inner = || async { load().await?; store().await };\ninner().await?;\nOk(())",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(
                obligations_of(&subject(body)),
                ["forward store"],
                "`{body}`"
            );
            assert!(
                nested_paths(&facts).contains(&SymbolPath::parse("load").expect("valid path")),
                "`{body}`"
            );
        }
        let inner = "let inner = |x: u32| { value?; load(x) };\n";
        for call in [
            "std::thread::spawn(move || inner(1));\nOk(())",
            "tokio::spawn(async move { inner(1) });\nOk(())",
            "items.iter().map(|x| inner(*x)).for_each(drop);\nOk(())",
        ] {
            let source_text = subject(&format!("{inner}{call}"));
            let facts = facts_of(&source_text);
            assert_eq!(facts.obligations, [], "`{call}`");
            assert_eq!(sites(&facts), ["2:29 Closure"], "`{call}`");
        }
        let facts = facts_of(&subject(
            "let get = |k: u32| -> Option<u32> { let v = map.get(k)?; Some(v) };\nget(1)?;\nOk(())",
        ));
        assert_eq!(sites(&facts), ["3:7"]);
        let source_text = subject(
            "my_macro! {\n    let inner = |x: u32| { load(x)?; store(x) };\n    \
             inner(1)?;\n}\nOk(())",
        );
        let facts = facts_of(&source_text);
        assert_eq!(obligations_of(&source_text), ["forward store"]);
        assert!(nested_paths(&facts).contains(&SymbolPath::parse("load").expect("valid path")));
    }

    #[test]
    fn let_closures_passed_by_name_are_unchanged() {
        let source_text = subject(
            "let attempt = || { value?; ping() };\nretry(attempt)?;\nretry(attempt)?;\nOk(())",
        );
        assert_eq!(
            positioned_obligations_of(&source_text),
            [
                "3:15 forward retry",
                "3:15 forward ping",
                "4:15 forward retry",
                "4:15 forward ping"
            ]
        );
        assert_eq!(sites_of(&source_text), ["2:25"]);
    }

    #[test]
    fn sites_of_let_closures_called_in_a_return_position_are_at_the_fn_depth() {
        let inner = "let inner = |x: u32| { value?; load(x) };\n";
        let facts = facts_of(&subject(&format!("{inner}inner(1)?;\nOk(())")));
        assert_eq!(sites(&facts), ["2:29"]);
        assert!(facts.has_own_depth_opaque_site());
        let facts = facts_of(&subject(&format!("{inner}inner(1).ok();\nOk(())")));
        assert_eq!(sites(&facts), ["2:29 Closure"]);
        assert!(!facts.has_own_depth_opaque_site());
        let cached = "let inner = || {\nlet r = cached.clone();\nr\n};\n";
        let facts = facts_of(&subject(&format!(
            "{cached}retry(|| inner())?;\ninner()?;\nOk(())"
        )));
        assert_eq!(sites(&facts), ["7:8"]);
        assert!(facts.has_own_depth_opaque_site());
    }

    #[test]
    fn calls_of_let_bound_fn_paths_are_reported_not_followed() {
        let fetch_pair = concat!(
            "impl Store {\n",
            "    fn subject(&self, a: u64, b: u64) -> Result<(Record, Record), Error> {\n",
            "        let fetch = Self::load;\n",
            "        Ok((fetch(self, a)?, fetch(self, b)?))\n",
            "    }\n",
            "}\n",
        );
        let facts = facts_of(fetch_pair);
        assert_eq!(facts.obligations, []);
        assert_eq!(sites(&facts), Vec::<String>::new());
        assert!(!facts.is_infallible());
        assert!(
            nested_paths(&facts).contains(&SymbolPath::parse("Self::load").expect("valid path"))
        );
        assert_eq!(
            fn_path_binding_calls_of(fetch_pair),
            ["4:13 fetch Self::load", "4:30 fetch Self::load"]
        );

        for (body, expected) in [
            (
                "let read = fs::read;\nread(p)?;\nOk(())",
                "3:1 read fs::read",
            ),
            (
                "let f = fs::read;\nlet g = f;\ng(p)?;\nOk(())",
                "4:1 g fs::read",
            ),
            ("let f = parse;\nf(p)?;\nOk(())", "3:1 f parse"),
            (
                "let f = &<T as Load>::load;\nf(p)?;\nOk(())",
                "3:1 f <T as Load>::load",
            ),
            (
                "let p = str::parse::<u32>;\np(s)?;\nOk(())",
                "3:1 p str::parse::<u32>",
            ),
            (
                "let f = fs::read;\nf(p).context(\"c\")?;\nOk(())",
                "3:1 f fs::read",
            ),
            (
                "let f = fs::read;\nlet r = f(p);\nr?;\nOk(())",
                "3:9 f fs::read",
            ),
            ("let f = fs::read;\nf(p).ok();\nOk(())", "3:1 f fs::read"),
            (
                "let f = fs::read;\nf(p).map_err(Error::Io)",
                "3:1 f fs::read",
            ),
            (
                "let f = fs::read;\nlet v = ps.iter().map(|p| f(p));\ndrop(v);\nOk(())",
                "3:27 f fs::read",
            ),
            (
                "let f = fs::read;\nlet inner = |p| f(p);\ninner(1)?;\nOk(())",
                "3:17 f fs::read",
            ),
            (
                "let f = fs::read;\nlet inner = |p| f(p);\nlet outer = || { inner(1)?; Ok(()) \
                 };\nouter()?;\nOk(())",
                "3:17 f fs::read",
            ),
        ] {
            let source_text = subject(body);
            let facts = facts_of(&source_text);
            assert_eq!(facts.obligations, [], "obligations of `{body}`");
            assert_eq!(sites(&facts), Vec::<String>::new(), "sites of `{body}`");
            assert_eq!(
                fn_path_binding_calls_of(&source_text),
                [expected],
                "`{body}`"
            );
        }

        let load = concat!(
            "impl Store {\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        let load = Self::load;\n",
            "        load(self)\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(fn_path_binding_calls_of(load), ["4:9 load Self::load"]);
        assert_eq!(obligations_of(load), Vec::<String>::new());
    }

    #[test]
    fn let_bindings_of_values_parameters_variants_and_closures_are_no_fn_paths() {
        for (source_text, expected) in [
            (
                subject("let v = make();\nlet f = v;\nf()?;\nOk(())"),
                vec!["forward f"],
            ),
            (
                "fn subject(cb: impl Fn() -> Result<(), Error>) -> Result<(), Error> {\nlet f = \
                 cb;\nf()?;\nOk(())\n}"
                    .to_owned(),
                vec!["forward f"],
            ),
            (
                "fn subject((cb, _x): (Cb, u32)) -> Result<(), Error> {\nlet f = cb;\nf()\n}"
                    .to_owned(),
                vec!["forward f"],
            ),
            (
                subject("let f = Error::Io;\nreturn Err(f(e));"),
                vec!["helper-error f ?"],
            ),
            (
                subject("let c = || load();\nlet f = c;\nf()?;\nOk(())"),
                vec!["forward f"],
            ),
            (
                subject("let f = fs::read;\nlet f = |p| load(p);\nf(1)?;\nOk(())"),
                vec!["forward load"],
            ),
            (
                subject("let f = fs::read;\nf = other;\nf(p)?;\nOk(())"),
                vec!["forward f"],
            ),
        ] {
            let facts = facts_of(&source_text);
            assert_eq!(facts.fn_path_binding_calls, [], "`{source_text}`");
            assert_eq!(obligations_of(&source_text), expected, "`{source_text}`");
        }
    }

    #[test]
    fn let_bound_fn_paths_shadowed_in_inner_scopes_return_after_the_scope() {
        for body in [
            "let f = fs::read;\n{ let f = |p| load(p); f(1)?; }\nf(p)?;\nOk(())",
            "let f = fs::read;\nlet g = |f: u32| load(f);\nf(p)?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(
                fn_path_binding_calls_of(&source_text),
                ["4:1 f fs::read"],
                "`{body}`"
            );
        }
        assert_eq!(
            obligations_of(&subject(
                "let f = fs::read;\n{ let f = |p| load(p); f(1)?; }\nf(p)?;\nOk(())"
            )),
            ["forward load"]
        );
    }

    #[test]
    fn let_bound_fn_paths_passed_by_name_or_matched_are_not_followed() {
        let passed = subject(
            "let f = fs::read;\nlet v = ps.iter().map(f).collect::<Result<Vec<_>, _>>()?;\nOk(())",
        );
        assert_eq!(obligations_of(&passed), Vec::<String>::new());
        assert_eq!(sites_of(&passed), ["3:56"]);
        assert_eq!(fn_path_binding_calls_of(&passed), Vec::<String>::new());
        let matched = subject(
            "let f = fs::read;\nmatch f(p) {\n    Ok(v) => Ok(v),\n    Err(e) => \
             Err(Error::W(e)),\n}",
        );
        assert_eq!(obligations_of(&matched), ["direct Error::W"]);
        assert_eq!(fn_path_binding_calls_of(&matched), ["3:7 f fs::read"]);
    }

    #[test]
    fn unattributed_sites_at_the_fn_depth_are_opaque_sites() {
        let cases = [
            ("value?;\nOk(())", vec!["2:6"]),
            ("self.field?;\nOk(())", vec!["2:11"]),
            ("handle.await??;\nOk(())", vec!["2:13", "2:14"]),
            ("(self.callback)(x)?;\nOk(())", vec!["2:19"]),
            ("r.into()", vec!["2:1"]),
            (
                "items.collect::<Result<Vec<_>, _>>()?;\nOk(())",
                vec!["2:37"],
            ),
            (
                "futures::future::try_join_all(futures).await?;\nOk(())",
                vec!["2:45"],
            ),
            ("Err(error)", vec!["2:1"]),
            ("let r = value;\nr", vec!["3:1"]),
            (
                "let x = Listener::spawn(a, b).await??;\nOk(())",
                vec!["2:36", "2:37"],
            ),
            (
                "(|| Listener::spawn(a, b))().await??;\nOk(())",
                vec!["2:35", "2:36"],
            ),
            ("Err(error.into())", vec!["2:1"]),
            ("Err(Error::from(error))", vec!["2:1"]),
        ];
        for (body, expected) in cases {
            let facts = facts_of(&subject(body));
            assert_eq!(facts.obligations, [], "obligations of `{body}`");
            assert_eq!(sites(&facts), expected, "sites of `{body}`");
        }
    }

    #[test]
    fn returned_deref_index_and_try_values_are_sites_at_the_start_of_the_returned_expression() {
        for (body, expected, obligations) in [
            ("*rows", "2:1", vec![]),
            ("rows[0]", "2:1", vec![]),
            ("outer()?", "2:1", vec!["forward outer"]),
            (
                "if a {\nreturn handle.await.map_err(Error::Join)?;\n}\nOk(())",
                "3:8",
                vec!["direct Error::Join"],
            ),
        ] {
            let source_text = subject(body);
            let facts = facts_of(&source_text);
            assert_eq!(sites(&facts), [expected], "sites of `{body}`");
            assert_eq!(obligations_of(&source_text), obligations, "`{body}`");
            assert!(!facts.is_infallible(), "fallibility of `{body}`");
        }
        let facts = facts_of(&subject("x?"));
        assert_eq!(sites(&facts), ["2:1", "2:2"]);
    }

    #[test]
    fn closures_passed_to_a_forwarded_call_are_unwrapped() {
        let source_text = subject("run(|e| Err(e))?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward run"]);
        assert_eq!(sites_of(&source_text), ["2:9"]);
        let source_text = subject("run(|| Err(make_error()))?;\nOk(())");
        assert_eq!(
            obligations_of(&source_text),
            ["forward run", "returned-from make_error ?"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn sites_of_in_place_scopes_are_at_the_fn_depth() {
        for body in [
            "async { pending?; Ok(()) }.await",
            "async { pending?; Ok(()) }.await?;\nOk(())",
            "let r = async { pending?; Ok(()) }.await;\nr",
            "let r = async { pending?; Ok(()) }.await;\nr?;\nOk(())",
            "let r = (|| { value?; Ok(()) })();\nr?;\nOk(())",
            "let r = (|| { value?; load() })();\nr?;\nOk(())",
            "tokio::try_join!(async { pending?; Ok(()) }, load())?;\nOk(())",
            "tokio::time::timeout(D, async { pending?; Ok(()) }).await??;\nOk(())",
            "tokio::time::timeout(D, async { pending?; Ok(()) }).await?",
            "(|| { value?; Ok(()) })()?;\nOk(())",
        ] {
            let facts = facts_of(&subject(body));
            assert!(facts.has_own_depth_opaque_site(), "opaque site of `{body}`");
        }
        let facts = facts_of(&subject(
            "async { pending.map_err(to_error)?; Ok(()) }.await",
        ));
        assert_eq!(sites(&facts), ["2:34"]);
    }

    #[test]
    fn in_place_scopes_passed_on_by_a_rebinding_leave_where_it_leaves() {
        for (scope, load_column, store_column) in [
            ("async { load()?; store() }.await", 23, 26),
            ("(|| { load()?; store() })()", 21, 24),
        ] {
            let forward_load = format!("2:{load_column} forward load");
            for (rebinding, expected, expected_sites) in [
                (
                    "let r = r.context(\"c\");\nr?;\nOk(())",
                    vec![forward_load.clone(), "4:2 forward store".to_owned()],
                    vec![],
                ),
                (
                    "let r = r.map(drop);\nr?;\nOk(())",
                    vec![forward_load.clone(), "4:2 forward store".to_owned()],
                    vec![],
                ),
                (
                    "let r = r;\nr",
                    vec![forward_load, format!("2:{store_column} forward store")],
                    vec![],
                ),
                (
                    "let r = r.map_err(Error::W);\nr?;\nOk(())",
                    vec![],
                    vec!["4:2"],
                ),
                (
                    "let r = other();\nr?;\nOk(())",
                    vec!["4:2 forward other".to_owned()],
                    vec![],
                ),
            ] {
                let source_text = subject(&format!("let r = {scope};\n{rebinding}"));
                assert_eq!(
                    positioned_obligations_of(&source_text),
                    expected,
                    "`{scope}` and `{rebinding}`"
                );
                assert_eq!(
                    sites_of(&source_text),
                    expected_sites,
                    "`{scope}` and `{rebinding}`"
                );
            }
        }
    }

    #[test]
    fn in_place_scopes_without_opaque_sites_forward_their_calls() {
        for body in [
            "async { load().await?; Ok(()) }.await?;\nOk(())",
            "let r = async { load()?; Ok(()) }.await;\nr",
            "let r = (|| { load()?; Ok(()) })();\nr?;\nOk(())",
            "tokio::time::timeout(D, async { load()?; Ok(()) }).await??;\nOk(())",
        ] {
            let source_text = subject(body);
            let facts = facts_of(&source_text);
            assert_eq!(sites(&facts), Vec::<String>::new(), "sites of `{body}`");
            assert!(
                obligations_of(&source_text).contains(&"forward load".to_owned()),
                "`{body}`"
            );
        }
    }

    #[test]
    fn unresolved_mappings_recorded_at_the_fn_depth_are_no_opaque_sites() {
        for body in [
            "send().map_err(to_status)?;\nOk(())",
            "match load() { Err(e) => Err(e.in_archive(1)), Ok(v) => Ok(v) }",
            "async { send().map_err(to_status)?; Ok(()) }.await?;\nOk(())",
            "async { send().map_err(to_status)?; Ok(()) }.await",
        ] {
            let source_text = subject(body);
            let facts = facts_of(&source_text);
            assert_eq!(sites(&facts), Vec::<String>::new(), "sites of `{body}`");
            let has_either_unknown = obligations_of(&source_text)
                .iter()
                .any(|obligation| obligation.starts_with("either-unknown"));
            assert!(has_either_unknown, "`{body}`");
        }
        assert_eq!(
            obligations_of(&subject("let c = || send().map_err(to_status);\nOk(())")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn literal_errors_and_quoted_code_are_no_opaque_sites() {
        for body in [
            "Err(())",
            "x.ok_or_else(|| 0)?;\nOk(())",
            "x.ok_or(\"missing\")?;\nOk(())",
            "let t = quote::quote! { let v = #f(input)?; };\nOk(())",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts), Vec::<String>::new(), "sites of `{body}`");
        }
    }

    #[test]
    fn err_bindings_under_anyhow_contexts_and_mappers_forward_the_matched_call() {
        for (body, obligation) in [
            (
                "if let Err(e) = load() { return Err(e.context(\"x\")); }\nOk(())",
                "forward load in context",
            ),
            (
                "if let Err(e) = load() { return Err(e.with_context(|| \"x\").into()); }\nOk(())",
                "forward load as Error",
            ),
            (
                "match load() { Err(e) => return Err(e).context(\"x\"), Ok(v) => v }\nOk(())",
                "forward load in context",
            ),
            (
                "match load() { Err(e) => Err(e).with_context(|| \"x\"), Ok(v) => Ok(v) }",
                "forward load in context",
            ),
            (
                "match load() { Err(e) => Err(anyhow::anyhow!(e)), Ok(v) => Ok(v) }",
                "forward load in context",
            ),
            (
                "match load() { Err(e) => Err(Error::from(e)), Ok(v) => Ok(v) }",
                "forward load as Error",
            ),
            (
                "match load() { Err(e) => Err(Other::from(e).into()), Ok(v) => Ok(v) }",
                "forward load as Error",
            ),
            (
                "match load() { Err(e @ Error::A(_)) => return Err(e), _ => {} }\nOk(())",
                "forward load",
            ),
            (
                "if let Err(e) = load() { return Err(e).map_err(Into::into); }\nOk(())",
                "forward load as Error",
            ),
            (
                "if let Err(e) = &load() { return Err(e.clone()); }\nOk(())",
                "forward load",
            ),
            (
                "match &load() { Err(e) => return Err(e.clone()), _ => {} }\nOk(())",
                "forward load",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [obligation], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            obligations_of(&subject(
                "if let Err(e) = load() { return Err(e).map_err(Error::Wrap); }\nOk(())"
            )),
            ["either load Error::Wrap"]
        );
        assert_eq!(
            obligations_of(&subject(
                "if let Err(e) = load() { return Err(e).map_err(classify); }\nOk(())"
            )),
            ["either-unknown load"]
        );
        assert_eq!(
            obligations_of(&subject(
                "if let Err(e) = parse(x).and_then(apply) { return Err(e.context(\"x\")); \
                 }\nOk(())"
            )),
            ["forward parse in context", "forward apply in context"]
        );
    }

    #[test]
    fn nameable_and_attributed_sites_are_not_opaque() {
        for body in [
            "load()?;\nOk(())",
            "let r = run().await;\nr?;\nOk(())",
            "res.map_err(Error::Mongo)?;\nOk(())",
            "send().map_err(to_status)?;\nOk(())",
            "Err(errors::transport(\"x\"))",
            "let v = match foo() { r => r? };\nOk(v)",
            "if let Err(e) = foo() { return Err(e); }\nOk(())",
            "timeout(d, load()).await??;\nOk(())",
            "decode(buf, |r| Ok(r))?;\nOk(())",
            "let c = || match foo() { r => r? };\nOk(())",
        ] {
            assert_eq!(sites_of(&subject(body)), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            obligations_of(&subject("let v = match foo() { r => r? };\nOk(v)")),
            ["forward foo"]
        );
        let source_text = "fn subject(fut: impl Future<Output = Result<(), Error>>) -> Result<(), \
                           Error> {\n    fut.await?;\n    Ok(())\n}";
        assert_eq!(obligations_of(source_text), ["forward fut"]);
        assert_eq!(sites_of(source_text), Vec::<String>::new());
    }

    #[test]
    fn origins_of_block_lets_end_with_their_block() {
        assert_eq!(
            descriptions_of(&subject(
                "let date = self.date;\nif c {\nlet date = load()?;\n} else {\ndate?;\n}\nOk(())"
            )),
            ["`date?` forwards `date`, bound from `self.date`"]
        );
        let source_text = "fn subject(fut: impl Future<Output = Result<(), Error>>) -> Result<(), \
                           Error> {\n    if c {\n        let fut = 1;\n    }\n    fut.await?;\n    \
                           Ok(())\n}";
        assert_eq!(obligations_of(source_text), ["forward fut"]);
        assert_eq!(sites_of(source_text), Vec::<String>::new());
    }

    #[test]
    fn catch_all_arms_on_unnamed_callees_are_sites_at_their_question_mark() {
        assert_eq!(
            sites_of(&subject("let v = match (self.f)() { r => r? };\nOk(v)")),
            ["2:34"]
        );
        assert_eq!(
            sites_of(&subject("let c = || match (self.f)() { r => r? };\nOk(())")),
            ["2:37 Closure"]
        );
    }

    #[test]
    fn opaque_sites_in_nested_scopes_keep_their_scope_kind() {
        for (body, expected) in [
            (
                "let s = cursor.map(|res| { let doc = res?; Ok(doc) });\nOk(())",
                vec!["2:41 Closure"],
            ),
            (
                "tokio::spawn(async move { value?; Ok(()) });\nOk(())",
                vec!["2:32 AsyncBlock"],
            ),
            (
                "let r: Result<(), E> = try { value? };\nOk(())",
                vec!["2:35 TryBlock"],
            ),
            (
                "let s = stream! { value?; yield 1; };\nOk(())",
                vec!["2:24 Generator"],
            ),
            (
                "let s = try_stream! { value?; };\nOk(())",
                vec!["2:28 Generator"],
            ),
            (
                "let s = items.map(|e| Err(e));\nOk(())",
                vec!["2:23 Closure"],
            ),
            ("let s = items.map(|s| s.name);\nOk(())", vec![]),
            ("let s = items.map(|r| r);\nOk(())", vec![]),
            ("tokio::spawn(async move { result });\nOk(())", vec![]),
            (
                "let h = tokio::spawn(async move { load().await?; Ok(()) });\nOk(())",
                vec![],
            ),
        ] {
            assert_eq!(sites_of(&subject(body)), expected, "`{body}`");
        }
    }

    #[test]
    fn question_marks_in_scopes_that_return_an_option_are_not_sites() {
        for body in [
            "let v = items.filter_map(|e| { let v = e.cached?; Some(v) });\nOk(())",
            "let v = x.and_then(|x| { let p = x.parent?; Some(p) });\nOk(())",
            "let v = x.map(|x| -> Option<u8> { x.parent? });\nOk(())",
            "let v = x.and_then(|x| { if x.a { return None; } x.b? });\nOk(())",
            "let f = async { let v = self.field?; Some(v) };\nOk(())",
        ] {
            assert_eq!(sites_of(&subject(body)), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            sites_of(&subject(
                "let v = items.map(|e| { let v = e.cached?; Ok(v) });\nOk(())"
            )),
            ["2:41 Closure"]
        );
    }

    #[test]
    fn question_marks_in_option_scopes_without_an_option_value_or_type_are_sites() {
        for (body, expected) in [
            (
                "let v = v.iter().map(|x| { let p = x.parent?; p.checked_add(1) });\nOk(())",
                "2:44 Closure",
            ),
            (
                "let f = async { let p = s.p?; p.first().copied() };\nOk(())",
                "2:28 AsyncBlock",
            ),
        ] {
            assert_eq!(sites_of(&subject(body)), [expected], "`{body}`");
        }
    }

    #[test]
    fn pattern_bindings_hide_outer_call_bindings() {
        for (body, expected) in [
            (
                "let res = load();\ndrop(res);\nlet s = cursor.map(|res| { res?; Ok(()) \
                 });\nOk(())",
                "4:31 Closure",
            ),
            (
                "let r = open();\ndrop(r);\nfor r in rx { r?; }\nOk(())",
                "4:16",
            ),
            (
                "let r = open();\ndrop(r);\nmatch x { Some(r) => { r?; } None => {} }\nOk(())",
                "4:25",
            ),
            (
                "let r = open();\ndrop(r);\nif let Some(r) = x { r?; }\nOk(())",
                "4:23",
            ),
            (
                "let r = open();\ndrop(r);\nlet (r, s) = pair;\nr?;\nOk(())",
                "5:2",
            ),
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts), [expected], "sites of `{body}`");
            assert_eq!(
                obligations_of(&subject(body)),
                Vec::<String>::new(),
                "`{body}`"
            );
            for callee in ["load", "open"] {
                let path = SymbolPath::parse(callee).expect("valid path");
                assert!(
                    !nested_paths(&facts).contains(&path),
                    "`{callee}` of `{body}`"
                );
            }
        }
    }

    #[test]
    fn in_place_let_bindings_in_generator_bodies_are_scanned_once() {
        let body = [
            "Ok(async_stream::try_stream! {",
            "    let named = async { load().await }.await;",
            "    named?;",
            "    let awaited = async { pending?; Ok::<_, Error>(1) }.await;",
            "    awaited?;",
            "    let called = (|| { pending?; Ok::<_, Error>(1) })();",
            "    called?;",
            "    yield 1;",
            "})",
        ]
        .join("\n");
        let facts = facts_of(&subject(&body));
        assert_eq!(sites(&facts), ["5:34 Generator", "7:31 Generator"]);
    }

    #[test]
    fn in_place_closures_and_awaited_async_blocks_are_scanned_once_at_the_fn_depth() {
        for (body, expected) in [
            (
                "std::thread::scope(|s| { s?; Ok(()) })",
                "`s?` forwards `s`, a parameter of a closure",
            ),
            (
                "(|| { value?; Ok(()) })()?;\nOk(())",
                "`value?` forwards an error whose source can't be traced",
            ),
            (
                "async { value?; Ok(()) }.await?;\nOk(())",
                "`value?` forwards an error whose source can't be traced",
            ),
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(
                facts
                    .opaque_sites
                    .iter()
                    .map(|opaque_site| (opaque_site.nested_scope, opaque_site.description.as_str()))
                    .collect::<Vec<_>>(),
                [(None, expected)],
                "`{body}`"
            );
        }
        assert_eq!(
            obligations_of(&subject("async { load().await?; Ok(()) }.await?;\nOk(())")),
            ["forward load"]
        );
        assert_eq!(
            obligations_of(&subject("async { load().await }.await")),
            ["forward load"]
        );
    }

    #[test]
    fn let_bound_in_place_scopes_run_at_the_fn_depth_if_their_value_leaves_it() {
        for body in [
            "let result = async { plan().await?; Ok(()) }.await;\nresult",
            "let result = (|| { plan()?; Ok(()) })();\nresult",
            "let result = async { plan().await?; Ok(()) }.await;\nresult?;\nOk(())",
            "let result = (|| { plan()?; Ok(()) })();\nreturn result.context(\"x\");",
            "let result = async { plan().await?; Ok(()) \
             }.await;\nlog(&result);\nresult.with_context(|| \"x\")",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward plan"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            sites_of(&subject(
                "let result = async { value?; Ok(()) }.await;\nresult"
            )),
            ["2:27"]
        );
        let kept = facts_of(&subject(
            "let result = async { value?; plan().await }.await;\nif let Err(e) = result { \
             warn(e); }\nOk(())",
        ));
        assert_eq!(kept.obligations, []);
        assert_eq!(sites(&kept), ["2:27 AsyncBlock"]);
        assert!(nested_paths(&kept).contains(&SymbolPath::parse("plan").expect("valid path")));
    }

    #[test]
    fn timed_out_async_blocks_run_at_the_fn_depth() {
        let source_text = subject(
            "tokio::time::timeout(D, async { load().await?; value?; Ok(()) }).await??;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["forward load", "forward tokio::time::timeout"]
        );
        assert_eq!(sites_of(&source_text), ["2:53"]);
    }

    #[test]
    fn unparsable_generator_bodies_keep_their_sites_nested() {
        let facts = facts_of(&subject(
            "Ok(try_stream! { for await x in input { x?; yield 1; } })",
        ));
        assert_eq!(sites(&facts), ["2:42 Generator"]);
    }

    #[test]
    fn site_descriptions_name_traced_origins() {
        let issue_body = [
            "let cursor = store.open()?;",
            "let pending = store.pending;",
            "pending?;",
            "Ok(cursor.map(|res| {",
            "    let doc = res?;",
            "    Ok(doc.message)",
            "}))",
        ]
        .join("\n");
        assert_eq!(
            descriptions_of(&subject(&issue_body)),
            [
                "`pending?` forwards `pending`, bound from `store.pending`",
                "`res?` forwards an item of `cursor`, bound from `store.open()`",
            ]
        );
        for (body, expected) in [
            (
                "for r in rx { r?; }\nOk(())",
                "`r?` forwards an item of `rx`",
            ),
            (
                "self.pending?;\nOk(())",
                "`self.pending?` forwards the field `self.pending`",
            ),
            (
                "let h = Listener::spawn(a, b);\nh.await?;\nOk(())",
                "`h.await?` forwards the join error of `h`, bound from `Listener::spawn(..)`",
            ),
            (
                "match x { Some(v) => { v?; } None => {} }\nOk(())",
                "`v?` forwards a value bound by a pattern of `x`",
            ),
            (
                "let f = |v: R| { v?; Ok(()) };\nOk(())",
                "`v?` forwards `v`, a parameter of a closure",
            ),
            (
                "Err(e.into())",
                "`Err(e.into())` returns an error whose source can't be traced",
            ),
            (
                "if let Some(e) = e { return Err(e); }\nOk(())",
                "`Err(e)` returns an error whose source can't be traced",
            ),
            (
                "let r = if c { a } else { b };\nr?;\nOk(())",
                "`r?` forwards `r`, bound from an `if`",
            ),
            (
                "x.ok_or_else(self.mk)?;\nOk(())",
                "`x.ok_or_else(..)?` forwards an error that `self.mk` builds",
            ),
            (
                "sqlx::query!(SELECT x FROM t WHERE id = load()?);\nOk(())",
                "a `?` in the unparsed arguments of `sqlx::query!` forwards an error whose source \
                 can't be traced",
            ),
        ] {
            assert_eq!(descriptions_of(&subject(body)), [expected], "`{body}`");
        }
        let source_text = "fn subject(res: R) -> Result<(), Error> {\n    res?;\n    Ok(())\n}";
        assert_eq!(
            descriptions_of(source_text),
            ["`res?` forwards the parameter `res`"]
        );
        let source_text = "async fn subject(x: R) -> Result<(), Error> {\n    let r = async { x \
                           }.await;\n    r.context(\"x\")?;\n    Ok(())\n}";
        assert_eq!(
            descriptions_of(source_text),
            [
                "`r.context(..)?` forwards `r`, bound from an awaited async block, whose value is \
                 the parameter `x`"
            ]
        );
        let source_text =
            "fn subject(x: R) -> Result<(), Error> {\n    match &x { e => e?, };\n    Ok(())\n}";
        assert_eq!(
            descriptions_of(source_text),
            ["`e?` forwards a value bound by a pattern of the parameter `x`"]
        );
        let source_text =
            "fn subject(cached: &R) -> Result<(), Error> {\n    cached.clone()?;\n    Ok(())\n}";
        assert_eq!(
            descriptions_of(source_text),
            ["`cached.clone()?` forwards the parameter `cached`"]
        );
        assert_eq!(
            descriptions_of(&subject(
                "self.pending_upload_result_of_the_previous_chunk.with_context(|| x)?;\nOk(())"
            )),
            ["a `?` forwards the field `self.pending_upload_result_of_the_previous_chunk`"]
        );
    }

    #[test]
    fn chained_closure_values_leave_the_fn_while_their_question_marks_stay_nested() {
        assert_eq!(
            sites_of(&subject("foo().and_then(|x| { x.a?; Err(e) })?;\nOk(())")),
            ["2:25 Closure", "2:28"]
        );
    }

    #[test]
    fn impl_future_fns_have_their_async_tail_at_the_fn_depth() {
        let source_text = concat!(
            "fn subject() -> impl Future<Output = Result<(), Error>> {\n",
            "    async move { value?; Ok(()) }\n",
            "}\n",
        );
        assert_eq!(sites_of(source_text), ["2:23"]);
    }

    #[test]
    fn messages_clones_and_helper_built_bindings_are_attributed() {
        for body in [
            "Err(format!(\"x {y}\"))",
            "Err(\"x\".to_owned())",
            "x.ok_or(String::from(\"missing\"))?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let source_text = subject("let e = Error::A;\nx.ok_or_else(|| e.clone())?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["direct Error::A"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text = format!(
            "fn make() -> Error {{ Error::A }}\n{}",
            subject("let e = make();\nErr(e)")
        );
        assert_eq!(obligations_of(&source_text), ["direct Error::A"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn constructor_fn_bindings_are_both_errors_and_calls() {
        let source_text = subject("let result = Handle::new(x);\nlog(&result);\nresult");
        assert_eq!(obligations_of(&source_text), ["forward Handle::new"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let body = "let e = Error::new_closed(x);\nErr(e)";
        assert_eq!(
            obligations_of(&format!(
                "impl Error {{ fn new_closed(x: u8) -> Self {{ Self(x) }} }}\n{}",
                subject(body)
            )),
            ["direct Error|Error::NewClosed|Error::new_closed"]
        );
        assert_eq!(
            obligations_of(&subject(body)),
            ["returned-from Error::new_closed Error"]
        );
    }

    #[test]
    fn literal_errors_are_no_sites() {
        for body in [
            "if a { return Err(()); }\nOk(())",
            "Err(false)",
            "Err(-1)",
            "Err('x'.to_string())",
            "x.ok_or(())?;\nOk(())",
            "x.ok_or_else(|| 0)?;\nOk(())",
            "let f = || -> Result<(), ()> { Err(()) };\nOk(())",
            "Ok(items.map(|item| item.ok_or(())))",
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn guarded_and_try_forwarding_arms_forward_the_call() {
        for body in [
            "let v = match load() { Ok(v) => v, Err(e) if c => return Err(e), Err(_) => 0 \
             };\nOk(())",
            "let v = match load() { Ok(v) => v, Err(e) => Err(e)? };\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn forwarding_arms_on_call_bindings_forward_the_call() {
        for body in [
            "let r = load();\nif let Err(e) = &r { return Err(e.clone()); }\nOk(())",
            "let r = load();\nmatch r { Err(e) => return Err(e), Ok(_) => {} }\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let source_text = subject(
            "let r = self.pending;\nmatch r { Err(e) => return Err(e), Ok(_) => {} }\nOk(())",
        );
        assert_eq!(sites_of(&source_text), ["3:28"]);
    }

    #[test]
    fn let_else_err_bindings_bind_the_callee() {
        let source_text = subject("let Err(e) = load() else { return Ok(()); };\nprobe();\nErr(e)");
        assert_eq!(obligations_of(&source_text), ["forward load"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text =
            subject("let Err(e) = load() else { return Ok(()); };\nErr(e.in_archive(1))");
        assert_eq!(obligations_of(&source_text), ["either-unknown load"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text =
            subject("let Err(e) = load() else { return Ok(()); };\nErr(e.context(\"x\"))");
        assert_eq!(obligations_of(&source_text), ["forward load in context"]);
        let source_text = subject(
            "let Some(e) = self.error.take() else { return Ok(()); };\nErr(e.in_archive(1))",
        );
        assert_eq!(sites_of(&source_text), ["3:1"]);
    }

    #[test]
    fn matches_that_keep_a_binding_of_a_call_bind_the_call() {
        let source_text = subject(
            "let r = match load() { Err(e @ Error::A) => return Err(e), r => r \
             };\nprobe();\nr?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["forward load", "forward load"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text = subject(
            "let e = match load() { Ok(v) => return Ok(v), Err(e) => e };\nprobe();\nErr(e)",
        );
        assert_eq!(obligations_of(&source_text), ["forward load"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text = subject("let r = match load() { Ok(v) => Ok(v), r => r };\nr?;\nOk(())");
        assert_eq!(sites_of(&source_text), ["3:2"]);
    }

    #[test]
    fn catch_all_arms_returning_their_binding_forward_the_scrutinee() {
        for body in [
            "match load() { Err(Error::A) => Ok(()), r => r }",
            "match load() { Ok(()) => Ok(()), other => other }",
            "if a {\nreturn match load() { Err(Error::A) => Ok(()), r => r };\n}\nOk(())",
            "let r = load();\nmatch r { Err(Error::A) => Ok(()), r => r }",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let source_text = subject(
            "match std::fs::remove_file(p) { Err(e) if e.kind() == NotFound => Ok(()), r => r }",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["forward std::fs::remove_file"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        assert_eq!(
            sites_of(&subject(
                "match (self.f)() { Err(Error::A) => Ok(()), r => r }"
            )),
            ["2:50"]
        );
    }

    #[test]
    fn or_else_and_map_or_else_closures_bind_the_receivers_error() {
        let pass_through = "if e.kind() == NotFound { Ok(()) } else { Err(e) }";
        for body in [
            format!("std::fs::remove_file(p).or_else(|e| {{ {pass_through} }})?;\nOk(())"),
            format!("std::fs::remove_file(p).or_else(|e| {pass_through})"),
            format!("let r = std::fs::remove_file(p);\nr.or_else(|e| {pass_through})"),
            "let v = std::fs::remove_file(p).map_or_else(|e| Err(e), |v| Ok(v))?;\nOk(v)"
                .to_owned(),
        ] {
            let source_text = subject(&body);
            assert_eq!(
                obligations_of(&source_text),
                ["forward std::fs::remove_file"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            sites_of(&subject("(self.f)().or_else(|e| Err(e))?;\nOk(())")),
            ["2:24"]
        );
        assert_eq!(
            sites_of(&subject("load().and_then(|e| Err(e))?;\nOk(())")),
            ["2:21"]
        );
    }

    #[test]
    fn question_marks_at_a_tail_site_return_the_inner_result() {
        for (body, expected) in [
            ("handle.await.map_err(Error::Join)?", vec!["2:1"]),
            ("outer()?", vec!["2:1"]),
            ("x?", vec!["2:1", "2:2"]),
            (
                "if a {\nreturn handle.await.map_err(Error::Join)?;\n}\nOk(())",
                vec!["3:8"],
            ),
            ("(|| handle.await.map_err(Error::Join)?)()", vec!["2:5"]),
            ("timeout(d, load()).await?", vec![]),
            ("timeout(d, async { load().await }).await?", vec![]),
            (
                "let c = || -> Result<(), Error> { handle.await.map_err(Error::Join)? };\nOk(())",
                vec![],
            ),
        ] {
            assert_eq!(sites_of(&subject(body)), expected, "`{body}`");
        }
        assert_eq!(
            descriptions_of(&subject("handle.await.map_err(Error::Join)?")),
            ["`handle.await.map_err(..)?` returns the error inside `handle`"]
        );
        assert_eq!(
            descriptions_of(&subject(
                "Listener::spawn(a, b).await.map_err(Error::Join)?"
            )),
            [
                "`Listener::spawn(..).await.map_err(..)?` returns the error that the task itself \
                 returns"
            ]
        );
    }

    #[test]
    fn returned_ok_or_sites_are_at_the_start_of_the_returned_expression() {
        let source_text =
            "fn subject(x: Option<()>, e: Error) -> Result<(), Error> {\n    x.ok_or(e)\n}";
        assert_eq!(sites_of(source_text), ["2:5"]);
        let source_text = "fn subject(x: Option<()>, f: F) -> Result<(), Error> {\n    x\n        \
                           .ok_or_else(f)\n}";
        assert_eq!(sites_of(source_text), ["2:5"]);
        let source_text = "fn subject(x: Option<()>, e: Error) -> Result<(), Error> {\n    \
                           x.ok_or(e)?;\n    Ok(())\n}";
        assert_eq!(sites_of(source_text), ["2:15"]);
    }

    #[test]
    fn typed_lets_and_aliases_of_call_bindings_bind_the_call() {
        for body in [
            "let r: Result<u8, Error> = load();\nr?;\nOk(())",
            "let r = load();\nlet s = r;\ns?;\nOk(())",
            "let r: Result<u8, Error> = load();\nlet s: Result<u8, Error> = r;\ns",
            "let Err(e): Result<u8, Error> = load() else { return Ok(()); };\nErr(e)",
            "load().or_else(|e: Error| Err(e))",
            "let r: Result<u8, Error> = async { load()?; Ok(1) }.await;\nr",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn clones_of_calls_forward_the_call() {
        let source_text = subject("let r = load();\nr.clone()?;\nload2().clone()?;\nOk(())");
        assert_eq!(
            obligations_of(&source_text),
            ["forward load", "forward load2"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        assert_eq!(
            sites_of(&subject("self.cached.clone()?;\nOk(())")),
            ["2:20"]
        );
    }

    #[test]
    fn own_methods_named_like_value_methods_are_callees() {
        let source_text = "struct Parser;\nimpl Parser {\nfn expect(&mut self, byte: u8) -> \
                           Result<(), Error> { Ok(()) }\nfn subject(&mut self) -> Result<(), \
                           Error> {\nself.expect(1)?;\nOk(())\n}\n}\n";
        assert_eq!(obligations_of(source_text), ["forward expect"]);
        assert_eq!(sites_of(source_text), Vec::<String>::new());
        assert_eq!(sites_of(&subject("self.expect(1)?;\nOk(())")), ["2:15"]);
    }

    #[test]
    fn own_methods_named_like_wrapper_methods_are_callees() {
        for (body, expected) in [
            ("self.instrument(job).await?;\nOk(())", "forward instrument"),
            ("self.boxed().await?;\nOk(())", "forward boxed"),
            (
                "let f = self.instrument(job);\nf.await?;\nOk(())",
                "forward instrument",
            ),
            (
                "Box::pin(self.instrument(job)).await?;\nOk(())",
                "forward instrument",
            ),
        ] {
            let source_text = format!(
                "struct Svc;\nimpl Svc {{\nasync fn instrument(&self, job: Job) -> Result<(), \
                 Error> {{ load(job).await }}\nasync fn boxed(&self) -> Result<(), Error> {{ \
                 load(1).await }}\nasync fn subject(&self, job: Job) -> Result<(), Error> \
                 {{\n{body}\n}}\n}}\n"
            );
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn awaited_collects_forward_the_method() {
        let source_text = subject("body.collect().await?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward collect"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        assert_eq!(sites_of(&subject("items.collect()?;\nOk(())")), ["2:16"]);
    }

    #[test]
    fn methods_on_held_state_build_helper_errors() {
        let source_text = subject(
            "let reader = Reader::new(b);\nif a { return Err(reader.corrupt(1)); }\nlet v = \
             x.ok_or_else(|| reader.corrupt(2))?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["helper-error corrupt ?", "helper-error corrupt Error"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text =
            "fn subject(reader: &mut Reader) -> Result<(), Error> {\nErr(reader.corrupt(1))\n}\n";
        assert_eq!(obligations_of(source_text), ["helper-error corrupt ?"]);
        assert_eq!(sites_of(source_text), Vec::<String>::new());
        let source_text = subject(
            "match load() { Err(e) if c => return Err(e.in_archive(1)), Err(e) => Err(e.into()), \
             Ok(()) => Ok(()) }",
        );
        assert_eq!(
            obligations_of(&source_text),
            ["forward load as Error", "either-unknown load"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        assert_eq!(
            sites_of(&subject("let e = self.error;\nErr(e.in_archive(1))")),
            ["3:1"]
        );
    }

    #[test]
    fn calls_of_error_closures_return_their_errors() {
        let source_text = subject(
            "let internal = |reason| Err(Error::Internal { reason });\nif a { return internal(1); \
             }\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["direct Error::Internal"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        let source_text =
            subject("let acquire = |x| { let y = get(x)?; Ok(y) };\nacquire(1)?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward get"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn let_closures_whose_value_is_an_error_build_it_where_they_are_used() {
        const FACTORY: &str = "let too_large = || Error::TooLarge { max };\n";
        for body in [
            "if a {\nreturn Err(too_large());\n}\nOk(())",
            "Err(too_large())",
            "x.ok_or(too_large())?;\nOk(())",
            "x.ok_or_else(|| too_large())?;\nOk(())",
            "x.ok_or_else(|| {\nlog();\ntoo_large()\n})?;\nOk(())",
            "x.ok_or_else(too_large)?;\nOk(())",
            "let check = |s: u64| {\nif s > 1 {\nreturn \
             Err(too_large());\n}\nOk(s)\n};\ncheck(2)?;\nOk(())",
        ] {
            let source_text = subject(&format!("{FACTORY}{body}"));
            assert_eq!(
                obligations_of(&source_text),
                ["direct Error::TooLarge"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        for (body, expected) in [
            (
                "let invalid = |p: &str| Error::Invalid(p.to_owned());\nErr(invalid(\"x\"))",
                &["direct Error::Invalid"][..],
            ),
            (
                "let internal = || Status::internal(\"x\");\nErr(internal())",
                &["direct Status|Status::Internal|Status::internal"],
            ),
            (
                "let wrapped = || Outer::V(Inner::X);\nErr(wrapped())",
                &["direct Outer::V"],
            ),
            (
                "let pick = || if c { Error::A } else { Error::B };\nErr(pick())",
                &["direct Error::A", "direct Error::B"],
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), expected, "`{body}`");
        }
        let anyhow_factory = "fn subject() -> anyhow::Result<()> {\nlet failed = || \
                              anyhow!(\"failed\");\nErr(failed())\n}";
        assert_eq!(obligations_of(anyhow_factory), ["direct anyhow::Error"]);
    }

    #[test]
    fn error_factories_convert_their_errors_as_their_value_does_in_place() {
        for (error_type, value, expected) in [
            (
                "Outer",
                "Error::TooLarge.into()",
                "direct Error::TooLarge as Outer",
            ),
            (
                "Outer",
                "Outer::from(Error::TooLarge)",
                "direct Error::TooLarge as Outer",
            ),
            (
                "Box<dyn std::error::Error>",
                "Box::new(Error::TooLarge)",
                "direct Error::TooLarge as Box",
            ),
            (
                "Top",
                "Mid::from(Error::TooLarge)",
                "direct Error::TooLarge as Mid",
            ),
        ] {
            for body in [
                "if a {\nreturn Err({e});\n}\nOk(())",
                "Err({e})",
                "match x {\nSome(_) => Err({e}),\nNone => Ok(()),\n}",
                "let check = || {\nif a {\nreturn Err({e});\n}\nOk(())\n};\ncheck()",
                "Err({e})?;\nOk(())",
                "x.ok_or({e})?;\nOk(())",
                "x.ok_or_else(|| {e})?;\nOk(())",
                "let error = {e};\nErr(error)",
            ] {
                let in_place = format!(
                    "fn subject() -> Result<(), {error_type}> {{\n{}\n}}",
                    body.replace("{e}", value)
                );
                let with_factory = format!(
                    "fn subject() -> Result<(), {error_type}> {{\nlet too_large = || \
                     {value};\n{}\n}}",
                    body.replace("{e}", "too_large()")
                );
                assert_eq!(
                    obligations_of(&with_factory),
                    obligations_of(&in_place),
                    "`{value}` in `{body}`"
                );
                assert_eq!(
                    sites_of(&with_factory),
                    sites_of(&in_place),
                    "`{value}` in `{body}`"
                );
            }
            let source_text = format!(
                "fn subject() -> Result<(), {error_type}> {{\nlet too_large = || \
                 {value};\nErr(too_large())\n}}"
            );
            assert_eq!(obligations_of(&source_text), [expected], "`{value}`");
        }
        let conversion = concat!(
            "enum Outer { Inner(Inner) }\n",
            "impl From<Inner> for Outer {\n",
            "    fn from(inner: Inner) -> Self { Self::Inner(inner) }\n",
            "}\n",
        );
        let in_place = format!(
            "{conversion}fn subject() -> Result<(), Outer> {{\nErr(Inner::TooLarge.into())\n}}"
        );
        let with_factory = format!(
            "{conversion}fn subject() -> Result<(), Outer> {{\nlet too_large = || \
             Inner::TooLarge.into();\nErr(too_large())\n}}"
        );
        assert_eq!(
            obligations_of(&with_factory),
            ["direct Outer::Inner|Inner::TooLarge"]
        );
        assert_eq!(obligations_of(&with_factory), obligations_of(&in_place));
    }

    #[test]
    fn mapped_calls_of_error_factories_keep_their_as_clause() {
        for (body, expected) in [
            (
                "let too_large = || Error::TooLarge { max };\nread_size().map_err(|_| \
                 too_large())?;\nOk(())",
                "either read_size Error::TooLarge",
            ),
            (
                "let too_large = |_| Error::TooLarge { max \
                 };\nread_size().map_err(too_large)?;\nOk(())",
                "either read_size Error::TooLarge",
            ),
            (
                "let io = |e| Error::Io(e);\nload().map_err(io)?;\nOk(())",
                "either load Error::Io",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn error_factories_passed_to_calls_forward_the_call() {
        let source_text = subject(
            "let too_large = || Error::TooLarge { max };\nread_bounded(max, too_large)?;\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["forward read_bounded"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn error_factory_parameters_hide_outer_bindings() {
        for (body, expected) in [
            (
                "let e = Error::A;\nlet wrap = |e| Error::Wrap(e);\nErr(wrap(x))",
                "direct Error::Wrap",
            ),
            (
                "let e = Error::A;\nlet wrap = |e| Error::Wrap(e);\nload().map_err(wrap)?;\nOk(())",
                "either load Error::Wrap",
            ),
            (
                "let e = Error::A;\nlet pass = |e| e;\nErr(pass(x))",
                "helper-error pass ?",
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), [expected], "`{body}`");
        }
    }

    #[test]
    fn lets_in_error_factory_bodies_hide_their_parameters() {
        let body = "let wrap = |e| {\nlet e = Error::B;\ne\n};\nErr(wrap(x))";
        assert_eq!(obligations_of(&subject(body)), ["direct Error::B"]);
    }

    #[test]
    fn shadowed_or_out_of_scope_error_factories_are_no_factories() {
        const FACTORY: &str = "let too_large = || Error::TooLarge { max };\n";
        for (body, expected) in [
            (
                "{factory}let too_large = other();\nErr(too_large())",
                "helper-error too_large ?",
            ),
            (
                "{factory}match x {\nSome(too_large) => Err(too_large()),\nNone => Ok(()),\n}",
                "helper-error too_large ?",
            ),
            (
                "{factory}let f = |too_large| Err(too_large());\nf(1)",
                "helper-error too_large ?",
            ),
            (
                "{factory}while let Some(too_large) = x {\nreturn Err(too_large());\n}\nOk(())",
                "helper-error too_large ?",
            ),
            (
                "{\n{factory}}\nErr(too_large())",
                "returned-from too_large Error",
            ),
        ] {
            let with_factory = subject(&body.replace("{factory}", FACTORY));
            let without_factory = subject(&body.replace("{factory}", ""));
            assert_eq!(
                obligations_of(&with_factory),
                obligations_of(&without_factory),
                "`{body}`"
            );
            assert_eq!(
                sites_of(&with_factory),
                sites_of(&without_factory),
                "`{body}`"
            );
            assert_eq!(obligations_of(&with_factory), [expected], "`{body}`");
        }
        let assigned = subject(&format!("{FACTORY}too_large = other;\nErr(too_large())"));
        assert_eq!(obligations_of(&assigned), ["helper-error too_large ?"]);
        assert_eq!(sites_of(&assigned), Vec::<String>::new());
    }

    #[test]
    fn bindings_of_error_factory_names_inside_their_use_keep_the_factory() {
        const FACTORY: &str = "let too_large = || Error::TooLarge { max };\n";
        for body in [
            "x.ok_or_else(|| {\nlet too_large = || other();\ntoo_large()\n})?;\nOk(())",
            "Err({\nlet too_large = || other();\ntoo_large()\n})",
            "Err(match x {\nSome(too_large) => too_large(),\nNone => too_large(),\n})",
        ] {
            let source_text = subject(&format!("{FACTORY}{body}"));
            assert_eq!(
                obligations_of(&source_text),
                ["direct Error::TooLarge"],
                "`{body}`"
            );
        }
    }

    #[test]
    fn qualified_calls_named_like_error_factories_are_no_factory_calls() {
        for factory in [
            "let too_large = || Error::TooLarge { max };\n",
            "let too_large = || Outer::from(Error::TooLarge);\n",
        ] {
            for body in [
                "Err(errors::too_large())",
                "x.ok_or_else(|| errors::too_large())?;\nOk(())",
            ] {
                let with_factory = subject(&format!("{factory}{body}"));
                let without_factory = subject(body);
                assert_eq!(
                    obligations_of(&with_factory),
                    obligations_of(&without_factory),
                    "`{factory}{body}`"
                );
                assert_eq!(
                    sites_of(&with_factory),
                    sites_of(&without_factory),
                    "`{factory}{body}`"
                );
            }
        }
    }

    #[test]
    fn closures_whose_values_are_not_all_built_errors_are_no_factories() {
        for closure in [
            "|| make()",
            "|| Outer::from(make())",
            "|| make().into()",
            "|| self.invalid()",
            "|e| e",
            "|| \"msg\"",
            "|| async { Error::A }",
            "|| Err(Error::A)",
        ] {
            let source_text = subject(&format!("let mk = {closure};\nx.ok_or_else(mk)?;\nOk(())"));
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "`{closure}`"
            );
            assert_eq!(
                descriptions_of(&source_text),
                ["`x.ok_or_else(..)?` forwards an error that `mk` builds"],
                "`{closure}`"
            );
            if closure.contains("Err(") {
                continue;
            }
            let source_text = subject(&format!("let mk = {closure};\nErr(mk(x))"));
            assert_eq!(
                obligations_of(&source_text),
                ["helper-error mk ?"],
                "`{closure}`"
            );
        }
        let factory_of_factory = subject("let a = || Error::A;\nlet b = || a();\nErr(b())");
        assert_eq!(obligations_of(&factory_of_factory), ["helper-error b ?"]);
        for closure in [
            "|e| if c { Error::A } else { make(e) }",
            "|e| if c { Error::A } else { e }",
            "|e| if c { Error::A } else { \"msg\" }",
        ] {
            assert_eq!(
                obligations_of(&subject(&format!("let pick = {closure};\nErr(pick(x))"))),
                ["helper-error pick ?"],
                "`{closure}`"
            );
        }
    }

    #[test]
    fn calls_of_error_factories_bound_with_let_return_their_errors() {
        let source_text = subject(
            "let too_large = || Error::TooLarge { max };\nlet error = too_large();\nif a \
             {\nreturn Err(error);\n}\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["direct Error::TooLarge"]);
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
    }

    #[test]
    fn calls_of_closures_of_calls_bound_with_let_forward_their_callee() {
        for body in [
            "let r = open();\nmatch r {\nErr(e) => return Err(e),\nOk(v) => Ok(v),\n}",
            "let r = open();\nr?;\nOk(())",
        ] {
            let source_text = subject(&format!("let open = || Store::open(p);\n{body}"));
            assert_eq!(
                obligations_of(&source_text),
                ["forward Store::open"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn try_join_async_operands_run_in_place() {
        let source_text = subject(
            "tokio::try_join!(async { load().await }, async { self.pending?; Ok(()) })?;\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["forward load"]);
        assert_eq!(sites_of(&source_text), ["2:62"]);
        let source_text = subject("tokio::try_join!(fut, load2())?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward load2"]);
        assert_eq!(sites_of(&source_text), ["2:31"]);
    }

    #[test]
    fn site_descriptions_render_the_operand_as_written() {
        assert_eq!(
            descriptions_of(&subject("self.r.map(|v| v + 1)?;\nOk(())")),
            ["`self.r.map(..)?` forwards the field `self.r`"]
        );
        assert_eq!(
            descriptions_of(&subject("let fut = async { 1 };\nfut.await?;\nOk(())")),
            ["`fut.await?` forwards `fut`, bound from an async block"]
        );
    }

    #[test]
    fn question_marks_on_err_values_return_no_inner_result() {
        for body in [
            "Err(Error::B)?",
            "match x { 0 => Err(Error::B)?, _ => Ok(()) }",
            "if c { Err(Error::B)? } else { Ok(()) }",
            "if c {\nreturn Err(Error::B.into())?;\n}\nOk(())",
            "Err(Error::B).map_err(|e| e)?",
            "Err(Error::B).map_err(Into::into)?;\nOk(())",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts), Vec::<String>::new(), "`{body}`");
            assert_eq!(
                obligations_of(&subject(body)),
                ["direct Error::B"],
                "`{body}`"
            );
        }
        let source_text = subject("match load() { Ok(v) => Ok(v), Err(e) => Err(e)? }");
        let facts = facts_of(&source_text);
        assert_eq!(sites(&facts), Vec::<String>::new());
        assert_eq!(obligations_of(&source_text), ["forward load"]);
    }

    #[test]
    fn value_constructors_passed_as_callables_are_no_sites() {
        for body in [
            "o.map_or_else(|| Err(Error::A), Ok)",
            "o.map_or(Err(Error::A), Some)?;\nOk(())",
            "let v = o.map_or_else(|| Err(Error::A), Ok)?;\nOk(v)",
            "os.into_iter().map(|o| o.map_or_else(|| Err(Error::A), Ok)).collect()",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts), Vec::<String>::new(), "`{body}`");
        }
        let source_text = subject("load().and_then(Ok)");
        let facts = facts_of(&source_text);
        assert_eq!(sites(&facts), Vec::<String>::new());
        assert_eq!(obligations_of(&source_text), ["forward load"]);
    }

    #[test]
    fn err_constructors_given_the_receivers_error_forward_its_callee() {
        for body in [
            "load().or_else(Err)",
            "load().map_or_else(Err, |v| Ok(v))",
            "let v = load().map_or_else(Err, |v| Ok(v))?;\nOk(v)",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts), Vec::<String>::new(), "`{body}`");
            assert_eq!(obligations_of(&subject(body)), ["forward load"], "`{body}`");
        }
        let source_text = "fn subject(x: R) -> Result<(), Error> {\n    x.or_else(Err)\n}";
        let facts = facts_of(source_text);
        assert_eq!(sites(&facts), ["2:15"]);
        assert_eq!(
            descriptions_of(source_text),
            ["`Err` returns the error of the parameter `x`"]
        );
        let source_text = subject("load().and_then(Err)");
        assert_eq!(sites_of(&source_text), ["2:1"]);
    }

    #[test]
    fn typed_and_aliased_bindings_of_sink_calls_are_unbound() {
        for body in [
            "let v: Result<Vec<u8>, Error> = xs.iter().map(|_| load()).collect();\nv",
            "let v: Result<Vec<u8>, Error> = xs.iter().map(|_| load()).collect();\nOk(v?)",
            "let v = xs.iter().map(|_| load()).collect::<Result<Vec<u8>, Error>>();\nlet w = v;\nw",
            "let v = xs.iter().map(|_| load()).collect::<Result<Vec<u8>, Error>>();\nmatch v { r \
             => r }",
            "let v: Result<Vec<u8>, Error> = try_join_all(fs).await;\nv",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts).len(), 1, "`{body}`");
            assert_eq!(
                obligations_of(&subject(body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
        let source_text = "fn subject(xs: Vec<R>) -> Result<Vec<u8>, Error> {\n    let v: \
                           Result<Vec<u8>, Error> = xs.into_iter().collect();\n    v\n}";
        let facts = facts_of(source_text);
        assert_eq!(sites(&facts), ["3:5"]);
        assert_eq!(obligations_of(source_text), Vec::<String>::new());
        assert_eq!(
            obligations_of(&subject(
                "let v = xs.iter().map(|_| load()).collect::<Result<Vec<u8>, Error>>();\nv"
            )),
            ["forward collect|map|iter"]
        );
    }

    #[test]
    fn error_parameters_of_passed_closures_shadow_outer_bindings() {
        let source_text = "fn subject(x: R) -> Result<(), Error> {\n    let e = load();\n    \
                           drop(e);\n    x.or_else(|e| Err(e))\n}";
        assert_eq!(
            descriptions_of(source_text),
            ["`Err(e)` returns the error of the parameter `x`"]
        );
        let source_text = "fn subject(x: R) -> Result<(), Error> {\n    let e = load();\n    \
                           drop(e);\n    x.map_or_else(|e| Err(e), |v| Ok(v))\n}";
        assert_eq!(
            descriptions_of(source_text),
            ["`Err(e)` returns the error of the parameter `x`"]
        );
    }

    #[test]
    fn rebound_error_parameters_bind_no_error() {
        for body in [
            "load().or_else(|e| { let e = self.err; Err(e) })",
            "load().or_else(|e| { drop(e); let e = self.err; Err(e) })",
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(sites(&facts).len(), 1, "`{body}`");
            assert_eq!(
                obligations_of(&subject(body)),
                Vec::<String>::new(),
                "`{body}`"
            );
            assert_eq!(
                descriptions_of(&subject(body)),
                ["`Err(e)` returns `e`, bound from `self.err`"],
                "`{body}`"
            );
        }
    }

    #[test]
    fn reassigned_bindings_are_untraced() {
        assert_eq!(
            descriptions_of(&subject(
                "let mut event = None;\nevent = parse();\nif let Some(event) = event { return \
                 event; }\nOk(())"
            )),
            ["`event` returns an error whose source can't be traced"]
        );
        assert_eq!(
            descriptions_of(&subject("let mut r = self.a;\nr = self.b;\nr?;\nOk(())")),
            ["`r?` forwards an error whose source can't be traced"]
        );
    }

    #[test]
    fn reassigned_task_handles_and_call_bindings_are_untraced() {
        let untraced_task = [
            "`h.await?` forwards the join error of an error whose source can't be traced",
            "`h.await??` forwards the error that the task itself returns",
        ];
        let untraced_thread =
            ["`h.join().map_err(..)?` returns the error inside the value of `h.join()`"];
        for (body, expected_obligations, expected_descriptions) in [
            (
                "let mut h = tokio::spawn(first());\nh = other;\nh.await??;\nOk(())",
                &[][..],
                &untraced_task[..],
            ),
            (
                "let mut h = tokio::spawn(first());\nif c {\nh.abort();\nh = \
                 tokio::spawn(second());\n}\nh.await??;\nOk(())",
                &[],
                &untraced_task,
            ),
            (
                "let mut h = std::thread::spawn(|| first());\nh = other;\nh.join().map_err(|_| \
                 Error::Panic)?",
                &["either join Error::Panic"],
                &untraced_thread,
            ),
            (
                "let mut h = std::thread::spawn(|| first());\nif c {\nh = std::thread::spawn(|| \
                 second());\n}\nh.join().map_err(|_| Error::Panic)?",
                &["either join Error::Panic"],
                &untraced_thread,
            ),
            (
                "let mut r = first();\nif c {\nr = second();\n}\nr",
                &[],
                &["`r` returns an error whose source can't be traced"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                expected_obligations,
                "`{body}`"
            );
            assert_eq!(
                descriptions_of(&source_text),
                expected_descriptions,
                "`{body}`"
            );
        }
    }

    #[test]
    fn call_bindings_reassigned_the_same_call_keep_forwarding_it() {
        for (body, expected_obligations, expected_descriptions) in [
            (
                "let mut r = load();\nfor _ in 0..3 {\nif r.is_ok() {\nbreak;\n}\nr = \
                 load();\n}\nr",
                &["forward load"][..],
                &[][..],
            ),
            (
                "let mut r = fetch(1);\nr = fetch(2);\nr?;\nOk(())",
                &["forward fetch"],
                &[],
            ),
            (
                "let mut r = load().map_err(Error::Io);\nr = load().map_err(Error::Io);\nr",
                &["either load Error::Io"],
                &[],
            ),
            (
                "let mut r = load();\nr = load().map_err(Error::Io);\nr",
                &[],
                &["`r` returns an error whose source can't be traced"],
            ),
            (
                "let mut r = retry(|| load());\nr = retry(|| load());\nr",
                &[],
                &["`r` returns an error whose source can't be traced"],
            ),
            (
                "let mut f = load().boxed();\nf = load().boxed();\nf.await?;\nOk(())",
                &["forward load"],
                &[],
            ),
            (
                "let mut f = load();\nf = load().boxed();\nf?;\nOk(())",
                &[],
                &["`f?` forwards an error whose source can't be traced"],
            ),
            (
                "let mut f = load().boxed();\nf = load();\nf?;\nOk(())",
                &[],
                &["`f?` forwards an error whose source can't be traced"],
            ),
            (
                "let mut f = load().boxed();\nf = load().instrument(span);\nf?;\nOk(())",
                &[],
                &["`f?` forwards an error whose source can't be traced"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                expected_obligations,
                "`{body}`"
            );
            assert_eq!(
                descriptions_of(&source_text),
                expected_descriptions,
                "`{body}`"
            );
        }
    }

    #[test]
    fn lets_in_blocks_bind_their_names_for_the_blocks_value() {
        for (body, expected) in [
            (
                "let v = { let r = load(); r }?;\nOk(())",
                &["forward load"][..],
            ),
            (
                "if a {\nreturn { let r = load(); r };\n}\nOk(())",
                &["forward load"],
            ),
            (
                "load()?;\nmatch o { Some(e) => { let e = Error::A; Err(e) } None => Ok(()) }",
                &["forward load", "direct Error::A"][..],
            ),
            (
                "if let Some(e) = o { let e = Error::A; Err(e) } else { Ok(()) }",
                &["direct Error::A"],
            ),
            (
                "match load() { Err(e) => { let e = Error::Wrap(e); Err(e) } Ok(v) => Ok(v) }",
                &["forward load"],
            ),
            (
                "v.into_iter().map(|e| { let e = Error::Wrap(e); Err(e) }).collect()",
                &["direct Error::Wrap"],
            ),
            (
                "load().or_else(|e| { let e = Error::A; Err(e) })",
                &["direct Error::A"],
            ),
            (
                "v.into_iter().map(|e| { let e = load(); e }).collect()",
                &["forward load"],
            ),
            (
                "let wrap = |e| { let e = Error::Wrap(e); e };\nload().map_err(wrap)?;\nOk(())",
                &["either load Error::Wrap"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn let_bound_in_place_scopes_mapped_on_their_exit_stay_nested() {
        for (let_bound, inline, expected) in [
            (
                "let r = async { load()?; Ok(()) }.await;\nr.map_err(|_| Error::Other)?;\nOk(())",
                "async { load()?; Ok(()) }.await.map_err(|_| Error::Other)?;\nOk(())",
                "direct Error::Other",
            ),
            (
                "let r = (|| { load()?; Ok(()) })();\nr.map_err(Error::Wrap)?;\nOk(())",
                "(|| { load()?; Ok(()) })().map_err(Error::Wrap)?;\nOk(())",
                "direct Error::Wrap",
            ),
            (
                "let r = async { load()?; Ok(()) }.await;\nr.map_err(|_| Error::Other)",
                "async { load()?; Ok(()) }.await.map_err(|_| Error::Other)",
                "direct Error::Other",
            ),
        ] {
            for body in [let_bound, inline] {
                let facts = facts_of(&subject(body));
                assert_eq!(obligations_of(&subject(body)), [expected], "`{body}`");
                assert!(
                    nested_paths(&facts).contains(&SymbolPath::parse("load").expect("valid path")),
                    "`{body}`"
                );
            }
        }
        assert_eq!(
            sites_of(&subject(
                "let r = (|| { x?; Ok(()) })();\nr.map_err(|_| Error::Other)?;\nOk(())"
            )),
            ["2:16 Closure"]
        );
    }

    #[test]
    fn uses_of_a_whole_value_arm_binding_forward_the_matched_call() {
        let in_match = |arm: &str| {
            subject(&format!(
                "match write() {{\nErr(e) if e.is_pipe() => {{}}\n{arm}\n}}\nOk(())"
            ))
        };
        for (arm, expected) in [
            (
                "r => { r.map_err(Failure::Local)?; }",
                "4:33 either write Failure::Local",
            ),
            (
                "r => r.map_err(Failure::Local)?,",
                "4:31 either write Failure::Local",
            ),
            (
                "r => { r.context(\"writing\")?; }",
                "4:28 forward write in context",
            ),
            ("r => { r?; }", "4:9 forward write"),
            ("r => return r,", "2:7 forward write"),
            ("r => { let o = r; o?; }", "4:20 forward write"),
            (
                "mut r => { r.map_err(Failure::Local)?; }",
                "4:37 either write Failure::Local",
            ),
            (
                "(r) => { r.map_err(Failure::Local)?; }",
                "4:35 either write Failure::Local",
            ),
            (
                "r if c => { r.map_err(Failure::Local)?; }",
                "4:38 either write Failure::Local",
            ),
            (
                "r @ Err(_) => { r.map_err(Failure::Local)?; }",
                "4:42 either write Failure::Local",
            ),
            (
                "r @ _ => { r.map_err(Failure::Local)?; }",
                "4:37 either write Failure::Local",
            ),
            ("ref r => { r.clone()?; }", "4:21 forward write"),
            (
                "r @ (Ok(_) | Err(_)) => { r.map_err(Failure::Local)?; }",
                "4:52 either write Failure::Local",
            ),
        ] {
            let source_text = in_match(arm);
            assert_eq!(
                positioned_obligations_of(&source_text),
                [expected],
                "`{arm}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{arm}`");
        }
        let source_text = subject(
            "let r = load();\nmatch r {\nErr(e) if e.is_pipe() => {}\nr => { \
             r.map_err(Failure::Local)?; }\n}\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["either load Failure::Local"]);
        let source_text = subject(
            "match write().await {\nErr(e) if e.is_pipe() => {}\nr => { r.context(\"x\")?; \
             }\n}\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), ["forward write in context"]);
    }

    #[test]
    fn arm_bindings_that_bind_no_call_keep_their_uses_as_written() {
        for (body, expected) in [
            (
                "match write() {\nr @ Ok(_) => { r.map_err(Failure::Local)?; }\nErr(_) => \
                 {}\n}\nOk(())",
                &["direct Failure::Local"][..],
            ),
            (
                "match write() {\nr @ (Ok(1) | Ok(2)) => { r.map_err(Failure::Local)?; }\n_ => \
                 {}\n}\nOk(())",
                &["direct Failure::Local"],
            ),
            (
                "match write() {\nErr(_) => {}\nr => { r.map_err(Failure::Local)?; }\n}\nOk(())",
                &["direct Failure::Local"],
            ),
            (
                "match (self.f)() {\nErr(e) if e.is_pipe() => {}\nr => { \
                 r.map_err(Failure::Local)?; }\n}\nOk(())",
                &["direct Failure::Local"],
            ),
            (
                "match write() {\nErr(e) if e.is_pipe() => {}\nr => { let r = flush(); r?; \
                 }\n}\nOk(())",
                &["forward flush"],
            ),
            (
                "if let r = write() { r.map_err(Failure::Local)?; }\nOk(())",
                &["direct Failure::Local"],
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), expected, "`{body}`");
        }
        let source_text = subject(
            "match write() {\nErr(e) if e.is_pipe() => {}\nmut r => { r = flush(); r?; \
             }\n}\nOk(())",
        );
        assert_eq!(obligations_of(&source_text), Vec::<String>::new());
        assert_eq!(sites_of(&source_text), ["4:26"]);
    }

    #[test]
    fn plain_question_mark_arms_forward_once_at_the_scrutinee() {
        for body in [
            "match write() {\nErr(e) if e.is_pipe() => {}\nr => r?,\n}\nOk(())",
            "match write() {\nErr(_) => {}\nr => r?,\n}\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(
                positioned_obligations_of(&source_text),
                ["2:7 forward write"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn catch_all_arms_after_an_arm_catching_every_error_bind_no_call() {
        for (body, expected) in [
            ("match load() { Err(_) => Ok(()), r => r }", &[][..]),
            (
                "match load() { Err(_) => Err(Error::A), r => r }",
                &["direct Error::A"],
            ),
            ("match load() { Err(e) => Ok(()), r => r }", &[]),
            ("match load() { Err(..) => Ok(()), r => r }", &[]),
            ("match load() { Err(e @ _) => Ok(()), r => r }", &[]),
            (
                "let r = load();\nmatch r { Err(_) => Ok(()), other => other }",
                &[],
            ),
            (
                "let r = match load() { Err(_) => return Ok(()), r => r };\nr",
                &[],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "`{body}`");
        }
    }

    #[test]
    fn in_place_closure_calls_are_elided_in_site_descriptions() {
        assert_eq!(
            descriptions_of(
                "fn subject(r: Result<(), Error>) -> Result<(), Error> {\n(|| r)()?;\nOk(())\n}"
            ),
            ["`(|| ..)()?` forwards the parameter `r`"]
        );
    }

    #[test]
    fn closures_passed_to_calls_in_a_return_position_are_unwrapped() {
        let attempt = "|| {\nif c { return Err(Error::Closed); }\nself.client.start_job(&job)\n}";
        for body in [
            format!("retry(3, {attempt})"),
            format!("retry(3, {attempt})?;\nOk(())"),
            format!("if a {{\nreturn retry(3, {attempt});\n}}\nOk(())"),
            format!("retry(3, {attempt}).await?;\nOk(())"),
        ] {
            assert_eq!(
                obligations_of(&subject(&body)),
                ["forward retry", "direct Error::Closed", "forward start_job"],
                "`{body}`"
            );
        }
        let async_closure = subject(
            "retry_async(|| async move {\nif c { return Err(Error::Closed); \
             }\nstart_job().await\n}).await",
        );
        assert_eq!(
            obligations_of(&async_closure),
            [
                "forward retry_async",
                "direct Error::Closed",
                "forward start_job"
            ]
        );
    }

    #[test]
    fn closures_whose_calls_the_fn_handles_stay_nested() {
        let source_text = subject(
            "let r = retry(|| { ping()?; Err(Error::Closed) });\nif r.is_err() { warn(); }\nOk(())",
        );
        let facts = facts_of(&source_text);
        assert_eq!(obligations_of(&source_text), Vec::<String>::new());
        let ping = SymbolPath::parse("ping").expect("valid path");
        assert!(nested_paths(&facts).contains(&ping));
        let source_text = subject("retry(|| { store.pending?; Ok(()) }).is_ok();\nOk(())");
        assert_eq!(sites_of(&source_text), ["2:25 Closure"]);
    }

    #[test]
    fn closures_without_exits_add_only_the_call() {
        for (body, callee) in [
            ("retry(3, || Ok(()))", "retry"),
            ("retry(|| 1)?;\nOk(())", "retry"),
            ("retry(|| x)", "retry"),
            ("retry(|| self.cached.clone())?;\nOk(())", "retry"),
            ("retry(|| v.unwrap())?;\nOk(())", "retry"),
            ("retry(|| { let n = 1; n })?;\nOk(())", "retry"),
            ("find_with(|x| Some(x.get()?))?;\nOk(())", "find_with"),
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                [format!("forward {callee}")],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn let_closures_passed_by_name_are_unwrapped() {
        for call in [
            "retry(3, attempt)",
            "retry(3, &attempt)",
            "retry(3, &mut attempt)",
        ] {
            let source_text = subject(&format!(
                "let attempt = || {{ ping()?; Err(Error::Closed) }};\n{call}"
            ));
            assert_eq!(
                obligations_of(&source_text),
                ["forward retry", "forward ping", "direct Error::Closed"],
                "`{call}`"
            );
        }
        let shadowed = subject(
            "let attempt = || ping();\nlet attempt = || retry(attempt);\nretry(attempt)?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&shadowed),
            ["forward retry", "forward retry"]
        );
    }

    #[test]
    fn obligations_of_let_closures_passed_by_name_are_at_the_outermost_such_call() {
        let positioned_obligations_of = |body: &str| positioned_obligations_of(&subject(body));
        let attempt = "let attempt = || {\nif c { return Err(Error::Closed); }\nping()\n};\n";
        assert_eq!(
            positioned_obligations_of(&format!("{attempt}retry(attempt)")),
            [
                "6:1 forward retry",
                "6:1 direct Error::Closed",
                "6:1 forward ping"
            ]
        );
        assert_eq!(
            positioned_obligations_of(&format!("{attempt}retry(attempt)?;\nOk(())")),
            [
                "6:15 forward retry",
                "6:15 direct Error::Closed",
                "6:15 forward ping"
            ]
        );
        assert_eq!(
            positioned_obligations_of(&format!(
                "{attempt}let outer = || retry(attempt);\nretry(outer)"
            )),
            [
                "7:1 forward retry",
                "7:1 forward retry",
                "7:1 direct Error::Closed",
                "7:1 forward ping"
            ]
        );
        assert_eq!(
            positioned_obligations_of(&format!("{attempt}retry(|| retry(attempt))")),
            [
                "6:1 forward retry",
                "6:10 forward retry",
                "6:10 direct Error::Closed",
                "6:10 forward ping"
            ]
        );
        assert_eq!(
            positioned_obligations_of(
                "retry(|| {\nif c { return Err(Error::Closed); }\nping()\n})"
            ),
            [
                "2:1 forward retry",
                "3:15 direct Error::Closed",
                "4:1 forward ping"
            ]
        );
    }

    #[test]
    fn several_and_nested_closures_passed_to_calls_are_unwrapped() {
        assert_eq!(
            obligations_of(&subject("with_both(|| load(), |x| store(x))")),
            ["forward with_both", "forward load", "forward store"]
        );
        assert_eq!(
            obligations_of(&subject(
                "outer(|| inner(|| {\nif c { return Err(Error::Closed); }\nload()\n}))"
            )),
            [
                "forward outer",
                "forward inner",
                "direct Error::Closed",
                "forward load"
            ]
        );
        let handled = subject("outer(|| {\nlet r = inner(|| load());\nr.ok();\nOk(())\n})");
        let facts = facts_of(&handled);
        assert_eq!(obligations_of(&handled), ["forward outer"]);
        let load = SymbolPath::parse("load").expect("valid path");
        assert!(nested_paths(&facts).contains(&load));
        assert_eq!(
            obligations_of(&subject("std::thread::scope(|_| retry(|| load()))")),
            ["forward retry", "forward load"]
        );
        assert_eq!(
            obligations_of(&subject(
                "tokio::spawn(async move { retry(|| load()).await }).await?"
            )),
            [
                "direct tokio::task::JoinError",
                "forward retry",
                "forward load"
            ]
        );
    }

    #[test]
    fn errors_of_closures_passed_to_a_mapped_call_take_its_mapping() {
        for (body, expected) in [
            (
                "retry(|| ping()).map_err(Error::Sql)?;\nOk(())",
                vec!["either retry Error::Sql", "either ping Error::Sql"],
            ),
            (
                "retry(|| ping()).context(\"c\")?;\nOk(())",
                vec!["forward retry in context", "forward ping in context"],
            ),
            (
                "retry(|| {\nif c { return Err(Error::Closed); \
                 }\nping()\n}).map_err(Error::Retry)?;\nOk(())",
                vec![
                    "either retry Error::Retry",
                    "direct Error::Closed into Error::Retry",
                    "either ping Error::Retry",
                ],
            ),
            (
                "retry(|| ping().map_err(Error::Io)).map_err(Into::into)?;\nOk(())",
                vec!["forward retry as Error", "either ping Error::Io"],
            ),
            (
                "outer(|| inner(|| load()).map_err(Error::Io)).map_err(Into::into)?;\nOk(())",
                vec![
                    "forward outer as Error",
                    "either inner Error::Io",
                    "either load Error::Io",
                ],
            ),
            (
                "outer(|| inner(|| load()).map_err(Error::Io)).map_err(Error::Outer)?;\nOk(())",
                vec![
                    "either outer Error::Outer",
                    "either inner Error::Outer",
                    "either load Error::Outer",
                ],
            ),
            (
                "retry(|| Err(Error::Closed)).map_err(Into::into)?;\nOk(())",
                vec!["forward retry as Error", "direct Error::Closed"],
            ),
            (
                "retry(|| Err(Error::Closed)).context(\"c\")?;\nOk(())",
                vec![
                    "forward retry in context",
                    "direct Error::Closed into anyhow::Error",
                ],
            ),
            (
                "retry(|| ping()).map_err(to_status)?;\nOk(())",
                vec!["either-unknown retry", "either-unknown ping"],
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), expected, "`{body}`");
        }
    }

    #[test]
    fn closures_passed_to_calls_that_leave_through_bindings_and_arms_are_unwrapped() {
        for (body, expected) in [
            (
                "let r = retry(|| ping());\nr?;\nOk(())",
                vec!["forward retry", "forward ping"],
            ),
            (
                "match retry(|| ping()) {\nOk(()) => Ok(()),\nErr(e) => Err(e),\n}",
                vec!["forward retry", "forward ping"],
            ),
            (
                "match retry(|| ping()) {\nOk(()) => Ok(()),\nErr(e) => Err(e.into()),\n}",
                vec!["forward retry as Error", "forward ping as Error"],
            ),
            (
                "match retry(|| ping()) {\nOk(()) => Ok(()),\nErr(e) => Err(Error::Retry(e)),\n}",
                vec!["either retry Error::Retry", "either ping Error::Retry"],
            ),
            (
                "if let Err(e) = retry(|| ping()) {\nreturn Err(Error::Retry(e));\n}\nOk(())",
                vec!["either retry Error::Retry", "either ping Error::Retry"],
            ),
            (
                "if let Err(e) = retry(|| ping()) {\nreturn Err(e);\n}\nOk(())",
                vec!["forward retry", "forward ping"],
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), expected, "`{body}`");
        }
    }

    #[test]
    fn async_blocks_passed_to_calls_are_unwrapped_except_for_known_shapes() {
        assert_eq!(
            obligations_of(&subject(
                "self.spawn_body(async move { store.register().await?; Err(Error::B) }).await"
            )),
            ["forward spawn_body", "forward register", "direct Error::B"]
        );
        assert_eq!(
            obligations_of(&subject(
                "retry(Box::pin(async move { store.register().await })).await"
            )),
            ["forward retry", "forward register"]
        );
        assert_eq!(
            obligations_of(&subject("retry(|| async { load().await }.boxed()).await")),
            ["forward retry", "forward load"]
        );
        let timed =
            subject("tokio::time::timeout(D, async { load().await?; Ok(()) }).await?;\nOk(())");
        let facts = facts_of(&timed);
        assert_eq!(obligations_of(&timed), ["forward tokio::time::timeout"]);
        let load = SymbolPath::parse("load").expect("valid path");
        assert!(nested_paths(&facts).contains(&load));
        assert_eq!(
            obligations_of(&subject(
                "rt.block_on(async {\nload().await?;\nif c { return Err(Error::A); \
                 }\nstore().await\n})"
            )),
            ["forward load", "direct Error::A", "forward store"]
        );
    }

    #[test]
    fn closures_passed_to_adaptors_sinks_and_spawn_fns_keep_their_own_rules() {
        for (body, expected) in [
            (
                "load().and_then(|x| { x.pending?; Ok(()) })",
                vec!["forward load"],
            ),
            ("load().or_else(|e| retry(e))", vec!["forward retry"]),
            (
                "items.iter().map(|x| parse(x)).collect::<Result<Vec<_>, _>>()?;\nOk(())",
                vec!["forward parse"],
            ),
            (
                "try_join_all(xs.iter().map(|x| async move { fetch(x).await })).await?;\nOk(())",
                vec!["forward fetch"],
            ),
            (
                "load().map_err(|e| Error::Load(e))?;\nOk(())",
                vec!["either load Error::Load"],
            ),
            (
                "load().inspect_err(|e| log(e))?;\nOk(())",
                vec!["forward load"],
            ),
            (
                "stream.map_ok(|v| v.len()).try_collect::<Vec<_>>().await?;\nOk(())",
                vec![],
            ),
            (
                "std::thread::Builder::new().spawn_scoped(s, move || \
                 drain(x)).context(\"c\")?;\nOk(())",
                vec!["forward spawn_scoped in context"],
            ),
            (
                "tokio::spawn(async move { load().await?; Ok(()) });\nOk(())",
                vec![],
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), expected, "`{body}`");
        }
        let retried =
            subject("tokio_retry::Retry::spawn(strategy, || async { load().await }).await");
        assert_eq!(obligations_of(&retried), Vec::<String>::new());
        assert_eq!(sites_of(&retried), ["2:1"]);
    }

    #[test]
    fn traced_spawns_return_their_join_errors_directly() {
        for (body, expected) in [
            (
                "let handle = tokio::spawn(run_indexer(cfg));\nlet stats = \
                 handle.await.map_err(Error::TaskJoin)??;\nOk(stats)",
                vec![
                    "forward run_indexer",
                    "direct tokio::task::JoinError into Error::TaskJoin",
                ],
            ),
            (
                "tokio::spawn(run()).await??;\nOk(())",
                vec!["forward run", "direct tokio::task::JoinError"],
            ),
            (
                "let entries = tokio::task::spawn_blocking(move || discover(&paths, \
                 mount_point()?)).await??;\nOk(entries)",
                vec![
                    "forward mount_point",
                    "forward discover",
                    "direct tokio::task::JoinError",
                ],
            ),
            (
                "let h = std::thread::spawn(move || work());\nh.join().map_err(|_| Error::Panic)?",
                vec![
                    "direct std::thread::Result into Error::Panic",
                    "forward work",
                ],
            ),
            (
                "tokio::spawn(async move { run().await?; Err(Error::A) }).await?",
                vec![
                    "forward run",
                    "direct Error::A",
                    "direct tokio::task::JoinError",
                ],
            ),
            (
                "let h = tokio::spawn(work());\nh.await?;\nOk(())",
                vec!["direct tokio::task::JoinError"],
            ),
            (
                "std::thread::scope(|s| {\nlet h = s.spawn(|| run());\nh.join().map_err(|_| \
                 Error::A)?\n})",
                vec!["forward run", "direct std::thread::Result into Error::A"],
            ),
            (
                "let fut = load();\ntokio::spawn(fut).await??;\nOk(())",
                vec!["forward load", "direct tokio::task::JoinError"],
            ),
            (
                "let work = || compute();\ntokio::task::spawn_blocking(work).await??;\nOk(())",
                vec!["forward compute", "direct tokio::task::JoinError"],
            ),
            (
                "tokio::spawn(run()).await.context(\"c\").map_err(Error::Local)??;\nOk(())",
                vec![
                    "forward run",
                    "direct tokio::task::JoinError into Error::Local",
                ],
            ),
            (
                "tokio::spawn(run()).await.map_err(Error::Local).context(\"c\")??;\nOk(())",
                vec![
                    "forward run",
                    "direct tokio::task::JoinError into anyhow::Error",
                ],
            ),
            (
                "tokio::spawn(run()).await?.map_err(Error::Task)?;\nOk(())",
                vec!["either run Error::Task", "direct tokio::task::JoinError"],
            ),
            (
                "std::thread::spawn(|| run()).join().expect(\"no panic\")",
                vec!["forward run"],
            ),
        ] {
            let source_text = subject(body);
            let mut obligations = obligations_of(&source_text);
            obligations.sort();
            let mut expected = expected;
            expected.sort_unstable();
            assert_eq!(obligations, expected, "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn traced_tasks_are_found_through_future_wrappers_and_references() {
        for (body, expected) in [
            (
                "tokio::spawn(run().in_current_span()).await??;\nOk(())",
                ["forward run", "direct tokio::task::JoinError"],
            ),
            (
                "tokio::spawn(async move { run().await }.instrument(span)).await??;\nOk(())",
                ["forward run", "direct tokio::task::JoinError"],
            ),
            (
                "tokio::spawn(Box::pin(run().with_current_subscriber())).await??;\nOk(())",
                ["forward run", "direct tokio::task::JoinError"],
            ),
            (
                "let mut h = tokio::spawn(run());\nh.abort();\n(&mut \
                 h).await.map_err(Error::TaskJoin)??;\nOk(())",
                [
                    "forward run",
                    "direct tokio::task::JoinError into Error::TaskJoin",
                ],
            ),
        ] {
            let source_text = subject(body);
            let mut obligations = obligations_of(&source_text);
            obligations.sort();
            let mut expected = expected;
            expected.sort_unstable();
            assert_eq!(obligations, expected, "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn traced_tasks_are_classified_by_the_fn_field_or_parameter_they_run() {
        let compute = format!(
            "fn compute() -> Result<(), Error> {{ Ok(()) }}\n{}",
            subject("tokio::task::spawn_blocking(compute).await??;\nOk(())")
        );
        assert_eq!(
            obligations_of(&compute),
            ["forward compute", "direct tokio::task::JoinError"]
        );
        let source_text = subject("tokio::spawn(self.fut).await??;\nOk(())");
        assert_eq!(
            obligations_of(&source_text),
            ["direct tokio::task::JoinError"]
        );
        assert_eq!(sites_of(&source_text), ["2:30"]);
        let source_text = "fn subject(fut: BoxFuture<'static, Result<(), Error>>) -> Result<(), \
                           Error> {\n    tokio::spawn(fut).await??;\n    Ok(())\n}";
        assert_eq!(
            obligations_of(source_text),
            ["direct tokio::task::JoinError"]
        );
        assert_eq!(sites_of(source_text), ["2:29"]);
        let anyhow_fn = "fn subject() -> anyhow::Result<()> {\n    \
                         tokio::spawn(run()).await.context(\"join\")??;\n    Ok(())\n}";
        assert_eq!(
            obligations_of(anyhow_fn),
            ["forward run", "direct tokio::task::JoinError"]
        );
    }

    #[test]
    fn untraceable_task_handles_stay_opaque_sites() {
        for (body, expected) in [
            ("self.handle.await??;\nOk(())", ["2:18", "2:19"]),
            ("for h in handles { h.await??; }\nOk(())", ["2:27", "2:28"]),
            (
                "while let Some(r) = set.join_next().await { r??; }\nOk(())",
                ["2:46", "2:47"],
            ),
            ("Listener::spawn(a, b).await??;\nOk(())", ["2:28", "2:29"]),
            (
                "Box::pin(Listener::spawn(a, b)).await??;\nOk(())",
                ["2:38", "2:39"],
            ),
            (
                "let h = Listener::spawn(a, b);\nh.await??;\nOk(())",
                ["3:8", "3:9"],
            ),
            (
                "let h = Listener::spawn(a, b);\nlet h = Box::pin(h);\nh.await??;\nOk(())",
                ["4:8", "4:9"],
            ),
        ] {
            let facts = facts_of(&subject(body));
            assert_eq!(facts.obligations, [], "obligations of `{body}`");
            assert_eq!(sites(&facts), expected, "sites of `{body}`");
        }
        let parameter = "fn subject(handle: JoinHandle<Result<(), Error>>) -> Result<(), Error> \
                         {\n    handle.await??;\n    Ok(())\n}";
        assert_eq!(obligations_of(parameter), Vec::<String>::new());
        assert_eq!(sites_of(parameter), ["2:17", "2:18"]);
        assert_eq!(
            descriptions_of(&subject(
                "let h = Listener::spawn(a, b);\nlet h = Box::pin(h);\nh.await??;\nOk(())"
            )),
            [
                "`h.await?` forwards the join error of `h`, bound from `Box::pin(..)`",
                "`h.await??` forwards the error that the task itself returns",
            ]
        );
        let matched = subject(
            "let h = tokio::spawn(run());\nmatch h.await {\nOk(r) => r,\nErr(e) => \
             Err(Error::Join(e)),\n}",
        );
        assert_eq!(obligations_of(&matched), ["direct Error::Join"]);
    }

    #[test]
    fn lets_in_inner_scopes_end_with_their_scope() {
        for inner in [
            "{ let h = tokio::spawn(run()); h.abort(); }",
            "if a { let h = tokio::spawn(run()); h.abort(); }",
            "let _c = || { let h = tokio::spawn(run()); h.abort(); };",
            "let _f = async { let h = tokio::spawn(run()); h.abort(); };",
            "{ let h = { let h = tokio::spawn(run()); h.abort(); 1 }; }",
        ] {
            let source_text = format!(
                "fn subject(h: JoinHandle<Result<(), Error>>) -> Result<(), Error> \
                 {{\n{inner}\nh.await??;\nOk(())\n}}"
            );
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "`{inner}`"
            );
            assert_eq!(sites_of(&source_text), ["3:8", "3:9"], "`{inner}`");
        }
        for (inner, expected) in [
            (
                "{ let attempt = || load(); attempt()?; }",
                &["forward load", "forward attempt"][..],
            ),
            (
                "let _c = || { let attempt = || load(); attempt };",
                &["forward attempt"],
            ),
        ] {
            let source_text = format!(
                "fn subject(attempt: fn() -> Result<(), Error>) -> Result<(), Error> \
                 {{\n{inner}\nattempt()\n}}"
            );
            assert_eq!(obligations_of(&source_text), expected, "`{inner}`");
        }
    }

    #[test]
    fn errors_of_unresolved_helpers_bound_with_let_are_helper_errors() {
        let source_text = concat!(
            "impl Lexer {\n",
            "    const fn error_here(&self, kind: Kind) -> LexError { LexError { kind } }\n",
            "    fn subject(&mut self) -> Result<(), LexError> {\n",
            "        let error = self.error_here(Kind::Block);\n",
            "        if self.at_end() {\n",
            "            return Err(error);\n",
            "        }\n",
            "        let r = self.lex();\n",
            "        r?;\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(source_text),
            ["helper-error error_here LexError", "forward lex"]
        );
        assert_eq!(sites_of(source_text), Vec::<String>::new());
        let closure = subject(
            "let invalid = |reason| self.invalid(reason);\nif a {\nreturn \
             Err(invalid(Reason::A));\n}\nOk(())",
        );
        assert_eq!(obligations_of(&closure), ["helper-error invalid ?"]);
        assert_eq!(sites_of(&closure), Vec::<String>::new());
    }

    #[test]
    fn awaited_futures_are_the_calls_they_wrap() {
        for (body, expected) in [
            ("Box::pin(create(s)).await", "forward create"),
            (
                "let f = Box::pin(create(s));\nf.await?;\nOk(())",
                "forward create",
            ),
            ("let f = Box::pin(create(s));\nf.await", "forward create"),
            (
                "let r = Box::pin(create(s)).await;\nr?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s).boxed();\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = std::pin::pin!(create(s));\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = Box::new(create(s));\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "Box::pin(create(s).boxed()).await?;\nOk(())",
                "forward create",
            ),
            (
                "std::pin::pin!(Box::pin(create(s))).await?;\nOk(())",
                "forward create",
            ),
            ("self.load().boxed().await?;\nOk(())", "forward load"),
            (
                "let f = create(s);\nlet g = Box::pin(f);\ng.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s);\nBox::pin(f).await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s);\nBox::new(f).await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = Box::pin(PreparedChild::create(s));\nf.await?;\nOk(())",
                "forward PreparedChild::create",
            ),
            (
                "let f = create(s);\ntokio::pin!(f);\nf.await?;\nOk(())",
                "forward create",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn adaptors_map_a_wrapped_future_as_the_future_it_wraps() {
        for body in [
            "Box::pin(create(s)).await.map_err(Error::Wrap)?;\nOk(())",
            "Box::pin(create(s).map_err(Error::Wrap)).await?;\nOk(())",
            "Box::pin(create(s)).map_err(Error::Wrap).await?;\nOk(())",
            "let f = Box::pin(create(s).map_err(Error::Wrap));\nf.await?;\nOk(())",
            "let f = Box::pin(create(s));\nf.await.map_err(Error::Wrap)?;\nOk(())",
            "let r = Box::pin(create(s).map_err(Error::Wrap)).await;\nr?;\nOk(())",
            "let r = Box::pin(create(s).map_err(Error::Wrap)).await;\nr",
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                ["either create Error::Wrap"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            obligations_of(&subject(
                "Box::pin(create(s)).await.map_err(Into::into)?;\nOk(())"
            )),
            ["forward create as Error"]
        );
        let anyhow_subject = "fn subject() -> anyhow::Result<()> \
                              {\nBox::pin(create(s)).await.context(\"x\")?;\nOk(())\n}";
        assert_eq!(
            obligations_of(anyhow_subject),
            ["forward create in context"]
        );
    }

    #[test]
    fn matches_on_wrapped_futures_forward_the_wrapped_call() {
        for (body, expected) in [
            (
                "match Box::pin(load()).await {\nErr(e) => Err(e),\nOk(v) => Ok(v),\n}",
                "forward load",
            ),
            (
                "let f = Box::pin(load());\nmatch f.await {\nErr(e) => Err(e),\nOk(v) => Ok(v),\n}",
                "forward load",
            ),
            (
                "let f = load();\nmatch Box::pin(f).await {\nErr(e) => Err(e),\nOk(v) => Ok(v),\n}",
                "forward load",
            ),
            (
                "let f = load();\nmatch Box::pin(f).await.map_err(Error::Wrap) {\nr => r,\n}",
                "either load Error::Wrap",
            ),
            (
                "let f = load().map_err(Error::Wrap);\nmatch Box::pin(f).await {\nr => r,\n}",
                "either load Error::Wrap",
            ),
            (
                "let f = load();\nmatch Box::pin(f.map_err(Error::Wrap)).await {\nr => r,\n}",
                "either load Error::Wrap",
            ),
            (
                "if let Err(e) = Box::pin(load()).await {\nreturn Err(Error::Wrap(e));\n}\nOk(())",
                "either load Error::Wrap",
            ),
            ("Box::pin(load()).await.or_else(|e| Err(e))", "forward load"),
            (
                "let f = load().boxed();\nmatch f.await {\nErr(e) => Err(e),\nOk(v) => Ok(v),\n}",
                "forward load",
            ),
            (
                "let f = load().boxed();\nif let Err(e) = f.await {\nreturn \
                 Err(Error::Wrap(e));\n}\nOk(())",
                "either load Error::Wrap",
            ),
            (
                "let f = load().instrument(span);\nif let Err(e) = f.await {\nreturn \
                 Err(e);\n}\nOk(())",
                "forward load",
            ),
            (
                "let f = load().boxed();\nlet v = match f.await {\nOk(v) => v,\nErr(e) => return \
                 Err(e),\n};\nOk(())",
                "forward load",
            ),
            (
                "let f = load().boxed();\nlet v = match f.await {\nr => r?,\n};\nOk(())",
                "forward load",
            ),
            (
                "let f = load().boxed();\nif let Err(e) = &f.await {\nreturn \
                 Err(e.clone());\n}\nOk(())",
                "forward load",
            ),
            (
                "let f = load().boxed();\nmatch &f.await {\nErr(e) => \
                 Err(Error::Wrap(e.clone())),\nOk(_) => Ok(()),\n}",
                "either load Error::Wrap",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrapped_values_that_are_not_calls_are_opaque_sites() {
        for (source_text, description) in [
            (
                "fn subject(fut: Fut) -> Result<(), Error> {\nBox::pin(fut).await?;\nOk(())\n}",
                "`Box::pin(..).await?` forwards the parameter `fut`",
            ),
            (
                "fn subject(fut: Fut) -> Result<(), Error> {\nlet f = \
                 Box::pin(fut);\nf.await?;\nOk(())\n}",
                "`f.await?` forwards `f`, bound from `Box::pin(..)`",
            ),
            (
                "fn subject(fut: Fut) -> Result<(), Error> {\nfut.boxed().await?;\nOk(())\n}",
                "`fut.boxed().await?` forwards the parameter `fut`",
            ),
            (
                "fn subject(&self) -> Result<(), Error> {\nBox::pin(self.fut).await?;\nOk(())\n}",
                "`Box::pin(..).await?` forwards the field `self.fut`",
            ),
            (
                "fn subject(&self) -> Result<(), Error> {\nlet f = \
                 Box::pin(self.fut);\nf.await?;\nOk(())\n}",
                "`f.await?` forwards `f`, bound from `Box::pin(..)`",
            ),
            (
                "fn subject(&self) -> Result<(), Error> {\nself.fut.boxed().await?;\nOk(())\n}",
                "`self.fut.boxed().await?` forwards the field `self.fut`",
            ),
            (
                "fn subject() -> Result<(), Error> {\nlet f = Box::pin(async { load().await \
                 });\nf.await?;\nOk(())\n}",
                "`f.await?` forwards `f`, bound from `Box::pin(..)`",
            ),
            (
                "fn subject() -> Result<(), Error> {\nlet f = Box::new(async { load().await \
                 });\nf.await?;\nOk(())\n}",
                "`f.await?` forwards `f`, bound from `Box::new(..)`",
            ),
            (
                "fn subject(fut: Fut) -> Result<(), Error> {\nlet fut = \
                 Box::pin(fut);\nfut.await?;\nOk(())\n}",
                "`fut.await?` forwards `fut`, bound from `Box::pin(..)`",
            ),
        ] {
            assert_eq!(
                obligations_of(source_text),
                Vec::<String>::new(),
                "`{source_text}`"
            );
            assert_eq!(
                descriptions_of(source_text),
                [description],
                "`{source_text}`"
            );
        }
        assert_eq!(
            sites_of("fn subject(&self) -> Result<(), Error> {\nBox::pin(self.fut).await\n}"),
            ["2:10"]
        );
        let rebound = subject("let f = load();\nlet r = Box::pin(f).await;\nr?;\nOk(())");
        assert_eq!(obligations_of(&rebound), Vec::<String>::new());
        assert_eq!(
            descriptions_of(&rebound),
            ["`r?` forwards `r`, bound from `Box::pin(..)`"]
        );
        assert_eq!(
            sites_of(&rebound),
            sites_of(&subject("let f = load();\nlet r = f.await;\nr?;\nOk(())"))
        );
    }

    #[test]
    fn wrapped_callable_parameters_forward_the_parameter() {
        for body in [
            "Box::pin(fut).await?;\nOk(())",
            "Box::new(fut).await?;\nOk(())",
            "let f = Box::pin(fut);\nf.await?;\nOk(())",
        ] {
            let source_text = format!(
                "fn subject(fut: impl Future<Output = Result<(), Error>>) -> Result<(), Error> \
                 {{\n{body}\n}}"
            );
            assert_eq!(obligations_of(&source_text), ["forward fut"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn boxed_closures_are_the_closures_they_box() {
        for (boxed, unboxed) in [
            ("retry(Box::new(|| ping()))", "retry(|| ping())"),
            (
                "let c = || ping();\nretry(Box::new(c))",
                "let c = || ping();\nretry(c)",
            ),
            (
                "let c = Box::new(|| ping());\nretry(c)",
                "let c = || ping();\nretry(c)",
            ),
        ] {
            let source_text = subject(boxed);
            assert_eq!(
                obligations_of(&source_text),
                ["forward retry", "forward ping"],
                "`{boxed}`"
            );
            assert_eq!(
                obligations_of(&source_text),
                obligations_of(&subject(unboxed)),
                "`{boxed}`"
            );
        }
        for (boxed, unboxed, expected) in [
            (
                "let c = Box::new(|| load());\nc()?;\nOk(())",
                "let c = || load();\nc()?;\nOk(())",
                "forward load",
            ),
            (
                "let c = Box::new(|| { let r = load(); r });\nc()?;\nOk(())",
                "let c = || { let r = load(); r };\nc()?;\nOk(())",
                "forward load",
            ),
            (
                "let wrap = Box::new(|e| { let e = Error::Wrap(e); e \
                 });\nload().map_err(wrap)?;\nOk(())",
                "let wrap = |e| { let e = Error::Wrap(e); e };\nload().map_err(wrap)?;\nOk(())",
                "either load Error::Wrap",
            ),
        ] {
            let source_text = subject(boxed);
            assert_eq!(obligations_of(&source_text), [expected], "`{boxed}`");
            assert_eq!(
                obligations_of(&source_text),
                obligations_of(&subject(unboxed)),
                "`{boxed}`"
            );
        }
        for body in [
            "let h = tokio::task::spawn_blocking(Box::new(|| compute()));\nh.await??;\nOk(())",
            "let h = std::thread::spawn(Box::new(move || compute()));\nh.join().unwrap()?;\nOk(())",
        ] {
            let source_text = subject(body);
            let mut obligations = obligations_of(&source_text);
            obligations.sort();
            let expected: &[&str] = if body.contains("join()") {
                &["forward compute"]
            } else {
                &["direct tokio::task::JoinError", "forward compute"]
            };
            assert_eq!(obligations, expected, "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn matches_on_adapted_call_bindings_forward_the_bound_call() {
        for (body, expected) in [
            (
                "let f = load();\nmatch f.map_err(Error::Wrap) {\nErr(e) => Err(e),\nOk(v) => \
                 Ok(v),\n}",
                "either load Error::Wrap",
            ),
            (
                "let f = load();\nmatch f.map_err(Error::Wrap) {\nr => r,\n}",
                "either load Error::Wrap",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrappers_around_their_own_binding_keep_its_call() {
        for (body, expected) in [
            (
                "let f = create(s);\nlet f = Box::pin(f);\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s);\nlet f = Box::new(f);\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s);\nlet f = std::pin::pin!(f);\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s);\nlet f = f.boxed();\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s);\nlet f = Box::pin(f.boxed());\nf.await?;\nOk(())",
                "forward create",
            ),
            (
                "let f = create(s).map_err(Error::Wrap);\nlet f = Box::pin(f);\nf.await?;\nOk(())",
                "either create Error::Wrap",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        for body in [
            "let fut = std::pin::pin!(fut);\nfut.await?;\nOk(())",
            "let fut = Box::pin(fut);\nfut.await?;\nOk(())",
            "let fut = fut.boxed();\nfut.await?;\nOk(())",
        ] {
            let source_text = format!(
                "fn subject(fut: impl Future<Output = Result<(), Error>>) -> Result<(), Error> \
                 {{\n{body}\n}}"
            );
            assert_eq!(obligations_of(&source_text), ["forward fut"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let sink = subject("let f = body.collect();\nlet f = Box::pin(f);\nf.await?;\nOk(())");
        assert_eq!(obligations_of(&sink), Vec::<String>::new());
        assert_eq!(
            descriptions_of(&sink),
            ["`f.await?` forwards `f`, bound from `Box::pin(..)`"]
        );
    }

    #[test]
    fn awaited_spawns_and_collects_behind_wrappers_are_awaited() {
        for body in [
            "Box::pin(tokio::spawn(run())).await??;\nOk(())",
            "std::pin::pin!(tokio::spawn(run())).await??;\nOk(())",
            "let handle = Box::pin(tokio::spawn(run()));\nhandle.await??;\nOk(())",
            "let handle = tokio::spawn(run());\nBox::pin(handle).await??;\nOk(())",
            "let handle = tokio::spawn(run());\nlet handle = \
             Box::pin(handle);\nhandle.await??;\nOk(())",
            "let handle = tokio::spawn(run());\nlet handle = \
             std::pin::pin!(handle);\nhandle.await??;\nOk(())",
            "let s = run().boxed();\nlet h = tokio::spawn(s);\nh.await??;\nOk(())",
            "let s = run().boxed();\ntokio::spawn(s).await??;\nOk(())",
        ] {
            let source_text = subject(body);
            let mut obligations = obligations_of(&source_text);
            obligations.sort();
            assert_eq!(
                obligations,
                ["direct tokio::task::JoinError", "forward run"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let collected = subject("Box::pin(body.collect()).await?;\nOk(())");
        assert_eq!(
            obligations_of(&collected),
            obligations_of(&subject("body.collect().await?;\nOk(())"))
        );
        assert_eq!(sites_of(&collected), Vec::<String>::new());
    }

    #[test]
    fn boxed_recursive_calls_are_recursion() {
        assert_eq!(
            obligations_of(&subject("Box::pin(subject()).await?;\nOk(())")),
            Vec::<String>::new()
        );
        let source_text = concat!(
            "impl S {\n",
            "async fn subject(&self, n: u32) -> Result<(), Error> {\n",
            "Box::pin(self.subject(n - 1)).await?;\n",
            "Ok(())\n",
            "}\n",
            "}\n",
        );
        assert_eq!(obligations_of(source_text), Vec::<String>::new());
    }

    #[test]
    fn wrapped_async_blocks_run_in_place_when_awaited() {
        assert_eq!(
            obligations_of(&subject(
                "Box::pin(async { load().await?; Err(Error::A) }).await"
            )),
            ["forward load", "direct Error::A"]
        );
        for body in [
            "async { load().await }.boxed().await?;\nOk(())",
            "std::pin::pin!(async { load().await }).await?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let source_text = subject("let r = Box::pin(async { load().await }).await;\nr?;\nOk(())");
        assert_eq!(
            positioned_obligations_of(&source_text),
            ["3:2 forward load"]
        );
        assert_eq!(sites_of(&source_text), Vec::<String>::new());
        for body in [
            "tokio::try_join!(Box::pin(async { load().await }), other())?;\nOk(())",
            "tokio::try_join!(std::pin::pin!(async { load().await }), other())?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                ["forward load", "forward other"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        for body in [
            "rt.block_on(Box::new(async { load().await }))?;\nOk(())",
            "rt.block_on(async { load().await }.instrument(span))?;\nOk(())",
            "rt.block_on(std::pin::pin!(async { load().await }))?;\nOk(())",
            "futures::executor::block_on(pin!(async { load().await }))?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        assert_eq!(
            obligations_of(&subject(
                "rt.block_on(std::pin::pin!(async { load().await?; Err(Error::A) }))"
            )),
            ["forward load", "direct Error::A"]
        );
        for body in [
            "tokio::time::timeout(D, Box::new(async { load().await })).await??;\nOk(())",
            "tokio::time::timeout(D, std::pin::pin!(async { load().await })).await??;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                ["forward load", "forward tokio::time::timeout"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrapped_calls_among_joined_and_timed_out_futures_forward_the_call() {
        for (body, expected) in [
            (
                "tokio::try_join!(Box::pin(load()), other())?;\nOk(())",
                &["forward load", "forward other"][..],
            ),
            (
                "tokio::try_join!(load().boxed(), other().instrument(span))?;\nOk(())",
                &["forward load", "forward other"],
            ),
            (
                "let f = load().boxed();\ntokio::try_join!(f, other())?;\nOk(())",
                &["forward load", "forward other"],
            ),
            (
                "tokio::time::timeout(D, load().boxed()).await??;\nOk(())",
                &["forward load", "forward tokio::time::timeout"],
            ),
            (
                "futures::future::try_join_all(ids.iter().map(|id| \
                 load(*id).boxed())).await?;\nOk(())",
                &["forward load"],
            ),
            (
                "stream.try_for_each_concurrent(4, |x| process(x).boxed()).await?;\nOk(())",
                &["forward process"],
            ),
            ("rt.block_on(load().boxed())?;\nOk(())", &["forward load"]),
            (
                "futures::executor::block_on(load().instrument(span))?;\nOk(())",
                &["forward load"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrapped_items_of_buffered_and_then_streams_forward_the_call() {
        for body in [
            "s.map(|id| load(id).boxed()).buffered(4).try_collect::<Vec<_>>().await?;\nOk(())",
            "s.map(|id| \
             load(id).boxed()).buffer_unordered(4).try_collect::<Vec<_>>().await?;\nOk(())",
            "s.then(|id| load(id).boxed()).try_collect::<Vec<_>>().await?;\nOk(())",
            "s.and_then(|id| load(id).boxed()).try_collect::<Vec<_>>().await?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward load"], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrapper_methods_that_nothing_awaits_are_calls() {
        for (body, expected) in [
            ("load().boxed()?;\nOk(())", "forward boxed"),
            ("load().instrument(span)?;\nOk(())", "forward instrument"),
            (
                "load().with_subscriber(s)?;\nOk(())",
                "forward with_subscriber",
            ),
            ("load().boxed()", "forward boxed"),
            ("let s = load().boxed();\ns?;\nOk(())", "forward boxed"),
            (
                "let s = load().boxed();\nmatch s {\nr => r,\n}",
                "forward boxed",
            ),
            (
                "let f = load();\nlet g = f.boxed();\ng?;\nOk(())",
                "forward boxed",
            ),
            (
                "load().with_subscriber(s).map_err(Error::Wrap)?;\nOk(())",
                "either with_subscriber Error::Wrap",
            ),
            (
                "let s = load().boxed();\ns.map_err(Error::Wrap)?;\nOk(())",
                "either boxed Error::Wrap",
            ),
            (
                "let s = load().boxed().map_err(Error::Wrap);\ns?;\nOk(())",
                "either boxed Error::Wrap",
            ),
            (
                "let s = load().boxed();\nmatch s {\nErr(e) => Err(e),\nOk(v) => Ok(v),\n}",
                "forward boxed",
            ),
            ("load().boxed().inspect(|_| ())?;\nOk(())", "forward boxed"),
            (
                "iter.try_for_each(|x| process(x).boxed())?;\nOk(())",
                "forward boxed",
            ),
            ("let c = || load().boxed();\nc()?;\nOk(())", "forward boxed"),
            ("(|| load().boxed())()?;\nOk(())", "forward boxed"),
            (
                "let c = || load().boxed();\nlet f = c();\nf?;\nOk(())",
                "forward boxed",
            ),
            (
                "let f = (|| load().boxed())();\nf?;\nOk(())",
                "forward boxed",
            ),
            (
                "let c = || load().boxed();\nlet f = c();\nf.map_err(Error::Wrap)?;\nOk(())",
                "either boxed Error::Wrap",
            ),
            (
                "ids.iter().map(|id| load(*id).boxed()).collect::<Result<Vec<_>, _>>()?;\nOk(())",
                "forward boxed",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        for (body, expected) in [
            (
                "load().boxed().context(\"x\")?;\nOk(())",
                "forward boxed in context",
            ),
            (
                "load().boxed().context(\"x\").await?;\nOk(())",
                "forward load in context",
            ),
        ] {
            let source_text = format!("fn subject() -> anyhow::Result<()> {{\n{body}\n}}");
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
        }
        let source_text = subject("load().boxed()?.await?;\nOk(())");
        assert_eq!(obligations_of(&source_text), ["forward boxed"]);
        assert_eq!(
            descriptions_of(&source_text),
            ["`load().boxed()?.await?` forwards the error inside the value of `load().boxed()`"]
        );
    }

    #[test]
    fn awaited_wrapper_methods_forward_the_wrapped_call() {
        for (body, expected) in [
            ("let s = load().boxed();\ns.await?;\nOk(())", "forward load"),
            (
                "let s = load().boxed();\nmatch s.await {\nr => r,\n}",
                "forward load",
            ),
            (
                "let f = load();\nlet g = f.boxed();\ng.await?;\nOk(())",
                "forward load",
            ),
            (
                "load().boxed().map_err(Error::Wrap).await?;\nOk(())",
                "either load Error::Wrap",
            ),
            (
                "load().boxed().inspect(|_| ()).await?;\nOk(())",
                "forward load",
            ),
            (
                "let s = load().boxed();\nmatch s.await {\nErr(e) => Err(e),\nOk(v) => Ok(v),\n}",
                "forward load",
            ),
            (
                "let s = load().boxed();\nif let Err(e) = s.await {\nreturn Err(e);\n}\nOk(())",
                "forward load",
            ),
            (
                "let s = load().boxed().map_err(Error::Wrap);\ns.await?;\nOk(())",
                "either load Error::Wrap",
            ),
            (
                "let s = load().boxed();\ns.await.map_err(Error::Wrap)?;\nOk(())",
                "either load Error::Wrap",
            ),
            (
                "let s = load().boxed();\ns.map_err(Error::Wrap).await?;\nOk(())",
                "either load Error::Wrap",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn awaited_calls_of_closures_whose_values_are_wrapped_forward_the_wrapped_call() {
        for (body, expected) in [
            (
                "let c = || load().boxed();\nc().await?;\nOk(())",
                "forward load",
            ),
            ("(|| load().boxed())().await?;\nOk(())", "forward load"),
            (
                "(|| load().boxed())().map_err(Error::Wrap).await?;\nOk(())",
                "either load Error::Wrap",
            ),
            (
                "let c = || load().instrument(span);\nc().await?;\nOk(())",
                "forward load",
            ),
            (
                "let c = || load().boxed();\nc().map_err(Error::Wrap).await?;\nOk(())",
                "either load Error::Wrap",
            ),
            ("let c = |x| load(x).boxed();\nc(1).await", "forward load"),
            (
                "let c = || { let r = load(); r.boxed() };\nc().await?;\nOk(())",
                "forward load",
            ),
            (
                "let c = || load().boxed();\nlet f = c();\nf.await?;\nOk(())",
                "forward load",
            ),
            (
                "let f = (|| load().boxed())();\nf.await?;\nOk(())",
                "forward load",
            ),
            (
                "let c = || load().boxed();\nlet f = c();\nlet f = f.await;\nf?;\nOk(())",
                "forward load",
            ),
            (
                "let c = || load().boxed();\nlet f = c();\nf.await.map_err(Error::Wrap)?;\nOk(())",
                "either load Error::Wrap",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), [expected], "`{body}`");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
        let both = subject("let c = || load().boxed();\nc()?;\nc().await?;\nOk(())");
        assert_eq!(obligations_of(&both), ["forward boxed", "forward load"]);
        for body in [
            "let c = || load().boxed();\ntokio::spawn(async move { c().await }).await??;\nOk(())",
            "let c = || load().boxed();\ntokio::spawn(c()).await??;\nOk(())",
            "let c = || load().boxed();\nlet h = tokio::spawn(c());\nh.await??;\nOk(())",
            "tokio::spawn((|| load().boxed())()).await??;\nOk(())",
        ] {
            let spawned = subject(body);
            let mut obligations = obligations_of(&spawned);
            obligations.sort();
            assert_eq!(
                obligations,
                ["direct tokio::task::JoinError", "forward load"],
                "`{body}`"
            );
            assert_eq!(sites_of(&spawned), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn wrapped_timeouts_forward_the_timed_out_call() {
        for body in [
            "Box::pin(tokio::time::timeout(D, load())).await??;\nOk(())",
            "std::pin::pin!(tokio::time::timeout(D, load())).await??;\nOk(())",
            "tokio::time::timeout(D, load()).boxed().await??;\nOk(())",
            "Box::pin(tokio::time::timeout(D, load()).boxed()).await??;\nOk(())",
        ] {
            let source_text = subject(body);
            let mut obligations = obligations_of(&source_text);
            obligations.sort();
            assert_eq!(
                obligations,
                ["forward load", "forward tokio::time::timeout"],
                "`{body}`"
            );
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "`{body}`");
        }
    }

    #[test]
    fn every_future_wrapper_is_peeled_in_awaits_passed_scopes_and_tasks() {
        for wrap in [
            "Box::pin({})",
            "Box::new({})",
            "{}.boxed()",
            "{}.boxed_local()",
            "{}.instrument(span)",
            "{}.in_current_span()",
            "{}.with_subscriber(s)",
            "{}.with_current_subscriber()",
            "std::pin::pin!({})",
            "core::pin::pin!({})",
            "pin!({})",
        ] {
            let wrapped = |future: &str| wrap.replace("{}", future);
            let awaited = subject(&format!("{}.await?;\nOk(())", wrapped("load()")));
            assert_eq!(obligations_of(&awaited), ["forward load"], "`{wrap}`");
            assert_eq!(sites_of(&awaited), Vec::<String>::new(), "`{wrap}`");
            let passed = subject(&format!(
                "retry({}).await",
                wrapped("async { ping().await }")
            ));
            let expected_passed: &[&str] = if wrap.contains("pin!") {
                &["forward retry"]
            } else {
                &["forward retry", "forward ping"]
            };
            assert_eq!(obligations_of(&passed), expected_passed, "`{wrap}`");
            let passed_closure = subject(&format!("retry({})", wrapped("(|| ping())")));
            assert_eq!(obligations_of(&passed_closure), expected_passed, "`{wrap}`");
            let spawned = subject(&format!(
                "tokio::spawn({}).await??;\nOk(())",
                wrapped("run()")
            ));
            let mut obligations = obligations_of(&spawned);
            obligations.sort();
            assert_eq!(
                obligations,
                ["direct tokio::task::JoinError", "forward run"],
                "`{wrap}`"
            );
            assert_eq!(sites_of(&spawned), Vec::<String>::new(), "`{wrap}`");
        }
    }

    #[test]
    fn spawned_scopes_in_macro_arguments_are_opaque_tasks() {
        let source_text =
            subject("tokio::spawn(std::pin::pin!(async { run().await })).await??;\nOk(())");
        assert_eq!(
            obligations_of(&source_text),
            ["direct tokio::task::JoinError"]
        );
        assert_eq!(
            descriptions_of(&source_text),
            ["`tokio::spawn(..).await??` forwards the error that the task itself returns"]
        );
    }

    #[test]
    fn future_wrapper_operand_recognizes_the_shared_list() {
        for wrapper in [
            "Box::pin(x)",
            "Box::new(x)",
            "x.boxed()",
            "x.boxed_local()",
            "x.instrument(s)",
            "x.in_current_span()",
            "x.with_subscriber(s)",
            "x.with_current_subscriber()",
            "std::pin::pin!(x)",
            "core::pin::pin!(x)",
            "pin!(x)",
            "pin!(x,)",
            "(Box::pin(x))",
        ] {
            let expr: syn::Expr = syn::parse_str(wrapper).expect("valid expression");
            let operand = future_wrapper_operand(&expr).map(|operand| expr_text::render(&operand));
            assert_eq!(operand, Some(Some("x".to_owned())), "`{wrapper}`");
        }
        for not_a_wrapper in [
            "Box::pin(a, b)",
            "Pin::new(x)",
            "foo::pin(x)",
            "x.boxed(a, b)",
            "pin!(a, b)",
            "pin!()",
            "self.boxed()",
            "(self).instrument(s)",
        ] {
            let expr: syn::Expr = syn::parse_str(not_a_wrapper).expect("valid expression");
            assert_eq!(
                future_wrapper_operand(&expr).map(|operand| expr_text::render(&operand)),
                None,
                "`{not_a_wrapper}`"
            );
        }
    }

    #[test]
    fn wrapped_futures_are_positioned_as_the_calls_they_wrap() {
        assert_eq!(
            positioned_obligations_of(&subject("Box::pin(load()).await")),
            ["2:10 forward load"]
        );
        assert_eq!(
            positioned_obligations_of(&subject("Box::pin(load()).await?;\nOk(())")),
            ["2:23 forward load"]
        );
        assert_eq!(
            positioned_obligations_of(&subject("let f = Box::pin(load());\nf.await?;\nOk(())")),
            ["3:8 forward load"]
        );
    }

    #[test]
    fn boxed_errors_bind_as_errors_and_not_as_futures() {
        assert_eq!(
            obligations_of(&subject("let e = Box::new(Error::A);\nErr(e)")),
            ["direct Error::A"]
        );
    }

    #[test]
    fn wrapped_async_blocks_under_closures_and_adaptors_are_the_blocks_they_wrap() {
        let async_block = "async { load().await }";
        let adapted =
            |future: &str| subject(&format!("{future}.await.map_err(Error::Wrap)?;\nOk(())"));
        let in_context = |future: &str| {
            format!(
                "fn subject() -> anyhow::Result<()> \
                 {{\n{future}.await.context(\"x\")?;\nOk(())\n}}"
            )
        };
        let closure_value =
            |future: &str| subject(&format!("let c = || {future};\nc().await?;\nOk(())"));
        let in_place = |future: &str| subject(&format!("(|| {future})().await?;\nOk(())"));
        let origins_of = |source_text: &str| -> Vec<String> {
            descriptions_of(source_text)
                .into_iter()
                .filter_map(|description| {
                    description
                        .split_once(" forwards ")
                        .map(|(_, origin)| origin.to_owned())
                })
                .collect()
        };
        let scope_kinds_of = |source_text: &str| -> Vec<Option<String>> {
            sites_of(source_text)
                .into_iter()
                .map(|site| site.split_once(' ').map(|(_, kind)| kind.to_owned()))
                .collect()
        };
        assert_eq!(
            obligations_of(&adapted(async_block)),
            ["direct Error::Wrap"]
        );
        assert_eq!(
            origins_of(&in_context(async_block)),
            ["an error whose source can't be traced"]
        );
        assert_eq!(
            obligations_of(&closure_value(async_block)),
            ["forward load"]
        );
        assert_eq!(
            descriptions_of(&in_place(async_block)),
            ["`(|| ..)().await?` forwards the result of an unnamed callee"]
        );
        for wrap in [
            "Box::pin({})",
            "Box::new({})",
            "{}.boxed()",
            "{}.boxed_local()",
            "{}.instrument(span)",
            "{}.in_current_span()",
            "{}.with_subscriber(s)",
            "{}.with_current_subscriber()",
            "std::pin::pin!({})",
            "core::pin::pin!({})",
            "pin!({})",
        ] {
            let wrapped = wrap.replace("{}", async_block);
            let mut source_texts = vec![
                (adapted(&wrapped), adapted(async_block)),
                (in_context(&wrapped), in_context(async_block)),
            ];
            if !wrap.contains("pin!") {
                source_texts.push((closure_value(&wrapped), closure_value(async_block)));
                source_texts.push((in_place(&wrapped), in_place(async_block)));
            }
            for (source_text, unwrapped) in source_texts {
                assert_eq!(
                    obligations_of(&source_text),
                    obligations_of(&unwrapped),
                    "`{source_text}`"
                );
                assert_eq!(
                    origins_of(&source_text),
                    origins_of(&unwrapped),
                    "`{source_text}`"
                );
                assert_eq!(
                    scope_kinds_of(&source_text),
                    scope_kinds_of(&unwrapped),
                    "`{source_text}`"
                );
            }
        }
    }

    /// # Returns
    ///
    /// The obligations of the fn `subject` in `source_text` that are unresolved closure values, as
    /// [`Obligation::is_unresolved_closure_value`] tells, as [`obligations_of`] gives them.
    fn unresolved_values_of(source_text: &str) -> Vec<String> {
        facts_of(source_text)
            .obligations
            .iter()
            .zip(obligations_of(source_text))
            .filter(|(obligation, _)| obligation.is_unresolved_closure_value)
            .map(|(_, described)| described)
            .collect()
    }

    /// # Returns
    ///
    /// The nested callees of the fn `subject` in `source_text`, sorted.
    fn nested_callees_of(source_text: &str) -> Vec<String> {
        let mut nested_callees: Vec<String> = facts_of(source_text)
            .nested_callees
            .iter()
            .map(|callee_path| callee_path.path.to_string())
            .collect();
        nested_callees.sort();
        nested_callees
    }

    /// # Returns
    ///
    /// A file with the method `subject` of an impl of `Jcb` running `body`, which declares the
    /// methods `state` and `hook` returning a `Ctx` and `job` returning `Self`, and with the free
    /// fns `make` returning a `Ctx` and `fetch` returning a `Result`.
    fn in_jcb(body: &str) -> String {
        format!(
            "impl Jcb {{\nfn state(&self) -> Ctx {{ Ctx }}\nfn job(id: u64) -> Self {{ Self \
             }}\nasync fn hook(&self) -> Ctx {{ Ctx }}\nfn subject(&self) -> Result<(), Error> \
             {{\n{body}\n}}\n}}\nfn make(id: u64) -> Ctx {{ Ctx }}\nfn fetch(id: u64) -> \
             Result<Ctx, Error> {{ load(id) }}"
        )
    }

    #[test]
    fn same_file_fns_declared_to_return_no_result_are_no_closure_value_exits() {
        for body in [
            "retry(|| make(1))",
            "retry(|| make(1))?;\nOk(())",
            "retry(|| self.state())",
            "retry(|| Self::job(1))",
            "retry(|| Jcb::job(1))",
            "retry(|| async move { self.hook().await })",
            "retry(|| Box::pin(self.hook()))",
            "retry(async move { Self::job(1) })",
            "retry(|| if c { make(1) } else { self.state() })",
            "retry(|| match c { 1 => make(1), _ => Self::job(2) })",
            "retry(|| { if c { return make(1); } make(2) })",
            "let build = || self.state();\nretry(build)",
        ] {
            let source_text = in_jcb(body);
            assert_eq!(obligations_of(&source_text), ["forward retry"], "`{body}`");
        }
        assert_eq!(
            obligations_of(&in_jcb("retry(|| fetch(1))")),
            ["forward retry", "forward fetch"]
        );
        assert_eq!(
            unresolved_values_of(&in_jcb("retry(|| fetch(1))")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn own_tail_and_try_sites_keep_calls_declared_to_return_no_result() {
        for (body, expected) in [
            ("make(1)", "forward make"),
            ("make(1)?;\nOk(())", "forward make"),
            ("self.state()?;\nOk(())", "forward state"),
            ("Self::job(1)", "forward Self::job"),
        ] {
            assert_eq!(obligations_of(&in_jcb(body)), [expected], "`{body}`");
        }
    }

    #[test]
    fn mapped_closure_values_and_associated_fns_called_as_methods_stay_exits() {
        assert_eq!(
            obligations_of(&in_jcb("retry(|| make(1).map_err(Into::into))")),
            ["forward retry", "forward make as Error"]
        );
        assert_eq!(
            obligations_of(&in_jcb("retry(|| self.job(1))")),
            ["forward retry", "forward job"]
        );
    }

    #[test]
    fn callable_parameters_declared_to_return_no_result_are_no_closure_value_exits() {
        let source_text = |body: &str| {
            format!(
                "fn subject<Make: FnOnce() -> Ctx, Build, Load>(make: Make, build: Build, notify: \
                 &dyn Fn(u64), ptr: fn(u8) -> Ctx, boxed: Box<dyn Fn() -> Ctx>, load: impl Fn() \
                 -> Load, fetch: impl Fn() -> Fut, run: impl AsyncFn() -> Ctx, wait: impl \
                 Future<Output = Ctx>) -> Result<(), Error> where Build: FnOnce() -> Ctx \
                 {{\n{body}\n}}"
            )
        };
        for body in [
            "retry(|| make())",
            "retry(|| build())",
            "retry(|| notify(1))",
            "retry(|| ptr(1))",
            "retry(|| boxed())",
            "retry(|| async move { run().await })",
        ] {
            assert_eq!(
                obligations_of(&source_text(body)),
                ["forward retry"],
                "`{body}`"
            );
        }
        for (body, callee) in [
            ("retry(|| load())", "load"),
            ("let make = other();\nretry(|| make())", "make"),
            ("retry(|| async move { fetch().await })", "fetch"),
            ("retry(|| async move { wait.await })", "wait"),
        ] {
            assert_eq!(
                obligations_of(&source_text(body)),
                ["forward retry".to_owned(), format!("forward {callee}")],
                "`{body}`"
            );
        }
    }

    #[test]
    fn return_types_that_may_be_results_keep_closure_value_exits() {
        let source_text = |body: &str| {
            format!(
                "type Outcome = Result<Ctx, Error>;\nimpl T {{ fn make() -> Ctx {{ Ctx }} }}\nuse \
                 crate::Ctx as Context;\nfn find() -> Option<Ctx> {{ None }}\nfn name() -> impl \
                 Display {{ 1 }}\nfn load() -> Outcome {{ fetch() }}\nfn aliased() -> Context {{ \
                 Context }}\nfn get<T>() -> T {{ T::default() }}\n#[cfg(a)]\nfn mixed() -> Ctx {{ \
                 Ctx }}\n#[cfg(b)]\nfn mixed() -> Result<Ctx, Error> {{ fetch() }}\nimpl Tr for \
                 Jcb {{ fn tr(&self) -> Ctx {{ Ctx }} }}\nimpl<V: Clone> Cache<V> {{\nfn \
                 state(&self) -> Ctx {{ Ctx }}\nfn value(&self) -> V {{ self.v.clone() }}\nfn \
                 subject<T: Default>(&self, other: &Jcb) -> Result<(), Error> {{\n{body}\n}}\n}}"
            )
        };
        for (body, callee) in [
            ("retry(|| find())", "find"),
            ("retry(|| name())", "name"),
            ("retry(|| load())", "load"),
            ("retry(|| aliased())", "aliased"),
            ("retry(|| get())", "get"),
            ("retry(|| mixed())", "mixed"),
            ("retry(|| self.tr())", "tr"),
            ("retry(|| Jcb::tr(other))", "Jcb::tr"),
            ("retry(|| self.value())", "value"),
            ("retry(|| T::default())", "default"),
            ("retry(|| T::make())", "make"),
            ("retry(|| other.state())", "state"),
        ] {
            let forward = format!("forward {callee}");
            assert_eq!(
                obligations_of(&source_text(body)),
                ["forward retry".to_owned(), forward.clone()],
                "`{body}`"
            );
            assert_eq!(
                unresolved_values_of(&source_text(body)),
                [forward],
                "`{body}`"
            );
        }
    }

    #[test]
    fn local_bindings_hide_same_file_fns_from_closure_values() {
        let source_text =
            |body: &str| format!("fn make(id: u64) -> Ctx {{ Ctx }}\n{}", subject(body));
        for body in [
            "retry(|make| make(1))",
            "let make = factory();\nretry(|| make(1))",
            "for make in makers {\nretry(|| make(1))?;\n}\nOk(())",
        ] {
            assert_eq!(
                obligations_of(&source_text(body)),
                ["forward retry", "forward make"],
                "`{body}`"
            );
        }
    }

    #[test]
    fn values_of_nested_closures_declared_to_return_no_result_are_no_nested_callees() {
        let source_text = |value: &str| {
            format!(
                "fn make(id: u64) -> Ctx {{ Ctx }}\n{}",
                subject(&format!(
                    "let v: Vec<Ctx> = ids.iter().map(|id| {value}).collect();\nhit(v)"
                ))
            )
        };
        assert_eq!(
            nested_callees_of(&source_text("make(*id)")),
            Vec::<String>::new()
        );
        assert_eq!(nested_callees_of(&source_text("load(*id)")), ["load"]);
    }

    #[test]
    fn closures_declaring_a_return_type_that_is_no_result_have_no_exits() {
        for body in [
            "retry(|| -> Ctx { load() })",
            "retry(|| -> Ctx { if c { return load(); } build() })",
            "let make = || -> Ctx { load() };\nretry(make)",
            "let make = || -> Ctx { load() };\nretry(|| make())",
            "let v = ids.iter().map(|id| -> Ctx { load(*id) });\nhit(v)",
        ] {
            let source_text = subject(body);
            let obligations = obligations_of(&source_text);
            assert!(
                !obligations.contains(&"forward load".to_owned()),
                "`{body}`: {obligations:?}"
            );
            assert!(
                !nested_callees_of(&source_text).contains(&"load".to_owned()),
                "`{body}`"
            );
        }
        let nested = subject("retry(|| -> Vec<Ctx> { ids.iter().map(|id| load(*id)).collect() })");
        assert_eq!(obligations_of(&nested), ["forward retry"]);
        assert_eq!(nested_callees_of(&nested), ["load"]);
        let in_impl = "impl Jcb {\nfn subject(&self) -> Result<(), Error> {\nretry(|| -> Self { \
                       load() })\n}\n}";
        assert_eq!(obligations_of(in_impl), ["forward retry"]);
        for opaque_self in [
            in_impl.replace("impl Jcb", "impl LoadResult"),
            in_impl.replace("impl Jcb", "trait Tr"),
        ] {
            assert_eq!(
                obligations_of(&opaque_self),
                ["forward retry", "forward load"],
                "`{opaque_self}`"
            );
        }
        let optional = subject("retry(|| -> Option<Ctx> { load() })");
        assert_eq!(obligations_of(&optional), ["forward retry"]);
        assert_eq!(nested_callees_of(&optional), ["load"]);
        let async_return = subject("retry(|| -> Fut { async move { return load(); } })");
        assert_eq!(obligations_of(&async_return), ["forward retry"]);
        assert_eq!(nested_callees_of(&async_return), ["load"]);
    }

    #[test]
    fn closures_declaring_a_return_type_that_may_be_a_result_keep_their_exits() {
        for body in [
            "retry(|| -> Result<Ctx, Error> { load() })",
            "retry(|| -> _ { load() })",
            "retry(|| -> T { load() })",
            "retry(|| -> Outcome { load() })",
        ] {
            let source_text = format!(
                "type Outcome = Result<Ctx, Error>;\nfn subject<T>() -> Result<(), Error> \
                 {{\n{body}\n}}"
            );
            assert_eq!(
                obligations_of(&source_text),
                ["forward retry", "forward load"],
                "`{body}`"
            );
            assert_eq!(
                unresolved_values_of(&source_text),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn unresolved_closure_values_are_flagged_where_the_closure_may_declare_its_return_type() {
        for (body, expected) in [
            ("retry(|| Ctx::job(1))", vec!["forward Ctx::job"]),
            ("retry(|| Ctx::job(1))?;\nOk(())", vec!["forward Ctx::job"]),
            (
                "retry(|| Ctx::job(1)).map_err(Error::Retry)",
                vec!["either Ctx::job Error::Retry"],
            ),
            ("retry(|| json!(x))", vec!["forward json!"]),
            ("retry(|x| x.len())", vec!["forward len"]),
            (
                "outer(|| inner(|| load()))",
                vec!["forward inner", "forward load"],
            ),
            (
                "let make = || Ctx::job(1);\nretry(make)",
                vec!["forward Ctx::job"],
            ),
            (
                "retry(|| { let n = 1; Ctx::job(n) })",
                vec!["forward Ctx::job"],
            ),
            (
                "retry(|| { let n = inner(|| check()?); Ctx::load(1) })",
                vec!["forward Ctx::load"],
            ),
            (
                "retry(|| { let n = async { check()? }; Ctx::load(1) })",
                vec!["forward Ctx::load"],
            ),
        ] {
            assert_eq!(unresolved_values_of(&subject(body)), expected, "`{body}`");
        }
        for body in [
            "retry(|| { check()?; Ctx::load(1) })",
            "retry(|| if c { Err(Error::Closed) } else { Ctx::load(1) })",
            "retry(|| { if c { return Ok(1); } Ctx::load(1) })",
            "retry(|| Ctx::load(1).map_err(Error::Load))",
            "retry(|| Ctx::load(1).context(\"loading\"))",
            "retry(|| Ctx::load(1).with_context(|| \"loading\"))",
            "retry(|| Ctx::load(1).and_then(check))",
            "retry(|| Ctx::load(1).or_else(recover))",
            "retry(|| ctx.find().ok_or(Error::Missing))",
            "retry(|| ctx.find().ok_or_else(|| Error::Missing))",
            "retry(|| if c { Ctx::load(1) } else { Err(Error::Closed) })",
            "retry(|| match c { 1 => Ctx::load(1), _ => Err(Error::Closed) })",
            "retry(|| async move { Ctx::load(1).await })",
            "retry(async move { Ctx::load(1).await })",
            "retry(|| -> Result<Ctx, Error> { Ctx::load(1) })",
            "Ctx::load(1)",
            "let r = retry(|| Ctx::load(1));\nr.ok();\nOk(())",
        ] {
            assert_eq!(
                unresolved_values_of(&subject(body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn variant_and_tuple_struct_closure_values_build_values() {
        for body in [
            "retry(|| Error::NotFound(id))",
            "retry(|| Self::NotFound(id))",
            "retry(|| NotFound(id))",
            "retry(|| Wrapper(id))",
            "retry(|| Error::Bad { id })",
            "retry(|| { return Error::NotFound(id); })",
            "retry(|| async move { Ctx::Job(id) })",
            "retry(|| if c { Ctx::Job(id) } else { return Ctx::Idle; })",
            "let make = || Error::NotFound(id);\nretry(make)",
            "retry(|| Ctx::Job(id))?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward retry"], "`{body}`");
            assert_eq!(
                unresolved_values_of(&source_text),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
        assert_eq!(
            obligations_of(&subject("let make = || Error::NotFound(id);\nOk(())")),
            Vec::<String>::new()
        );
        assert_eq!(
            obligations_of(&subject("retry(|| Ctx::Job(id)).map_err(Error::Wrap)")),
            ["either retry Error::Wrap"]
        );
    }

    #[test]
    fn constructor_fns_and_variants_outside_closure_values_stay_calls() {
        for (body, expected) in [
            ("retry(|| Error::not_found(id))", "forward Error::not_found"),
            ("retry(|| Ctx::new(id))", "forward Ctx::new"),
            (
                "retry(|| Box::new(Error::NotFound(id)))",
                "forward Error::NotFound",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                ["forward retry", expected],
                "`{body}`"
            );
            assert_eq!(unresolved_values_of(&source_text), [expected], "`{body}`");
        }
        let generic = "fn subject<T>() -> Result<(), Error> {\nretry(|| T::Build(id))\n}";
        assert_eq!(unresolved_values_of(generic), ["forward Build"]);
        for (body, expected) in [
            ("Step::Load(id)?;\nOk(())", &["forward Step::Load"][..]),
            ("Step::Load(id)", &["forward Step::Load"]),
            (
                "retry(|| Step::Load(id).map_err(Error::Wrap))",
                &["forward retry", "either Step::Load Error::Wrap"],
            ),
            (
                "retry(|| async move { Step::Load(id).await })",
                &["forward retry", "forward Step::Load"],
            ),
            (
                "retry(|| Err(Error::NotFound(id)))",
                &["forward retry", "direct Error::NotFound"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "`{body}`");
            assert_eq!(
                unresolved_values_of(&source_text),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
    }

    #[test]
    fn closure_values_that_are_also_ordinary_exits_are_not_flagged() {
        for body in [
            "let c = Ctx::load(1)?;\nretry(|| Ctx::load(1))",
            "retry(|| Ctx::load(1))?;\nCtx::load(1)",
        ] {
            assert_eq!(
                unresolved_values_of(&subject(body)),
                Vec::<String>::new(),
                "`{body}`"
            );
        }
        assert_eq!(
            unresolved_values_of(&subject("retry(|| Ctx::load(1))?;\nretry(|| Ctx::load(2))")),
            ["forward Ctx::load", "forward Ctx::load"]
        );
    }

    #[test]
    fn task_handles_run_under_a_timeout_are_traced() {
        for (body, expected) in [
            (
                "let h = tokio::spawn(work());\ntimeout(d, h).await???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "timeout(d, tokio::spawn(work())).await???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let mut h = tokio::spawn(async { load().await });\ntimeout(d, &mut \
                 h).await???;\nOk(())",
                vec![
                    "forward load",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout_at(t, Box::pin(h)).await???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout_at",
                ],
            ),
            (
                "let h = tokio::spawn(work());\nBox::pin(timeout(d, h)).await???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\nstd::pin::pin!(timeout(d, \
                 Box::pin(h))).await???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
        for body in [
            "timeout(d, h).await???;\nOk(())",
            "let h = tokio::spawn(work(), 1);\ntimeout(d, h).await???;\nOk(())",
            "let mut h = tokio::spawn(work());\nh = other();\ntimeout(d, h).await???;\nOk(())",
            "let h = tokio::spawn(work());\ntimeout(d, h).await.map(f)???;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), ["forward timeout"], "{body}");
            assert_eq!(sites_of(&source_text).len(), 2, "{body}");
        }
    }

    #[test]
    fn task_handles_run_under_an_adapted_or_blocked_on_timeout_are_traced() {
        for (body, expected) in [
            (
                "let h = tokio::task::spawn_blocking(|| load());\ntimeout(d, h).await.map_err(|_| \
                 Error::Timeout)???;\nOk(())",
                vec![
                    "forward load",
                    "direct tokio::task::JoinError",
                    "either timeout Error::Timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout(d, \
                 h).await?.map_err(Error::Join)??;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError into Error::Join",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout(d, h).await.expect(\"in time\")??;\nOk(())",
                vec!["forward work", "direct tokio::task::JoinError"],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout(d, h).await.unwrap()??;\nOk(())",
                vec!["forward work", "direct tokio::task::JoinError"],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout(d, h).await.context(\"c\")???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout in context",
                ],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout(d, h).await.inspect(f)???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\ntimeout(d, h).await.inspect_err(f)???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\nfutures::executor::block_on(timeout(d, \
                 h))???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\nblock_on(rt, timeout(d, h))???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
            (
                "let h = tokio::spawn(work());\nrt.block_on(timeout(d, h))???;\nOk(())",
                vec![
                    "forward work",
                    "direct tokio::task::JoinError",
                    "forward timeout",
                ],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn let_bound_results_of_traced_joins_forward_what_the_task_runs() {
        for (body, expected) in [
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = h.await.expect(\"no \
                 panic\");\nr",
                vec!["2:35 forward load"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = \
                 h.await.unwrap();\nr?;\nOk(())",
                vec!["4:2 forward load"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = h.await?;\nr",
                vec!["3:16 direct tokio::task::JoinError", "2:35 forward load"],
            ),
            (
                "let h = std::thread::spawn(|| load());\nlet r = h.join().expect(\"no panic\");\nr",
                vec!["2:31 forward load"],
            ),
            (
                "let h = tokio::spawn(work());\nlet r = h.await.expect(\"no panic\");\nr",
                vec!["2:22 forward work"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = h.await.expect(\"no \
                 panic\");\nr.map_err(Error::Load)",
                vec!["2:35 either load Error::Load"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = h.await.expect(\"no \
                 panic\").map_err(Error::Load);\nr?;\nOk(())",
                vec!["4:2 either load Error::Load"],
            ),
            (
                "let h = tokio::spawn(work());\nlet h = h.await.unwrap();\nh",
                vec!["2:22 forward work"],
            ),
            (
                "let h = tokio::spawn(work());\nlet r = h.await.expect(\"no \
                 panic\").map_err(Error::Work);\nr?;\nOk(())",
                vec!["4:2 either work Error::Work"],
            ),
            (
                "let h = tokio::spawn(work().map_err(Error::Work));\nlet r = h.await.expect(\"no \
                 panic\").context(\"c\");\nr?;\nOk(())",
                vec!["4:2 forward work in context"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = \
                 h.await.unwrap();\nlet s = r;\ns",
                vec!["2:35 forward load"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(positioned_obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
        for (body, expected) in [
            (
                "let h = tokio::spawn(self.fut);\nlet r = h.await.expect(\"no panic\");\nr",
                "4:1",
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet mut r = \
                 h.await.unwrap();\nr = other();\nr",
                "5:1",
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), Vec::<String>::new(), "{body}");
            assert_eq!(sites_of(&source_text), [expected], "{body}");
        }
    }

    #[test]
    fn ok_bindings_of_a_timeout_forward_what_the_future_runs() {
        for (body, expected) in [
            (
                "match timeout(d, async { load().await }).await {\n    Ok(r) => r,\n    Err(_) => \
                 Err(Error::Timeout),\n}",
                vec!["2:26 forward load", "4:15 direct Error::Timeout"],
            ),
            (
                "if let Ok(r) = timeout(d, load()).await {\n    return r;\n}\nErr(Error::Timeout)",
                vec!["2:27 forward load", "5:1 direct Error::Timeout"],
            ),
            (
                "if ready && let Ok(r) = timeout(d, load()).await {\n    r?;\n}\nOk(())",
                vec!["3:6 forward load"],
            ),
            (
                "let f = load();\nmatch timeout(d, f).await {\n    Ok(r) => \
                 r.map_err(Error::Load),\n    Err(_) => Err(Error::Timeout),\n}",
                vec!["2:9 either load Error::Load", "5:15 direct Error::Timeout"],
            ),
            (
                "match rt.block_on(timeout(d, async { load().await })) {\n    Ok(r) => r,\n    \
                 Err(_) => Err(Error::Timeout),\n}",
                vec!["2:38 forward load", "4:15 direct Error::Timeout"],
            ),
            (
                "rt.block_on(timeout(d, async { load().await }))??;\nOk(())",
                vec!["2:49 forward load", "2:48 forward timeout"],
            ),
            (
                "block_on(timeout(d, async { load().await }))??;\nOk(())",
                vec!["2:46 forward load", "2:45 forward timeout"],
            ),
            (
                "match timeout(d, load()).await.inspect_err(f) {\n    Ok(r) => r,\n    Err(_) => \
                 Err(Error::Timeout),\n}",
                vec!["2:18 forward load", "4:15 direct Error::Timeout"],
            ),
            (
                "while let Ok(r) = timeout(d, load()).await {\n    r?;\n}\nOk(())",
                vec!["3:6 forward load"],
            ),
            (
                "match timeout(d, load()).await {\n    Ok(Ok(v)) => Ok(v),\n    Ok(r) => { let r \
                 = other(); r }\n    Err(_) => Err(Error::Timeout),\n}",
                vec!["4:24 forward other", "5:15 direct Error::Timeout"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(positioned_obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
        for (body, expected) in
            [
                (
                    "match timeout(d, self.reply).await {\n    Ok(r) => r,\n    Err(_) => \
                     Err(Error::Timeout),\n}",
                    "3:14",
                ),
                (
                    "let h = tokio::spawn(work());\nmatch timeout(d, h).await {\n    Ok(r) => \
                     r?,\n    Err(_) => return Err(Error::Timeout),\n};\nOk(())",
                    "4:15",
                ),
                (
                    "match timeout(d, tokio::spawn(work())).await {\n    Ok(r) => r?,\n    Err(_) \
                     => return Err(Error::Timeout),\n};\nOk(())",
                    "3:15",
                ),
                (
                    "match timeout(d, load()).await.map(f) {\n    Ok(r) => r,\n    Err(_) => \
                     Err(Error::Timeout),\n}",
                    "3:14",
                ),
                (
                    "match other().await {\n    Ok(r) => r,\n    Err(_) => Err(Error::Timeout),\n}",
                    "3:14",
                ),
                (
                    "let t = timeout(d, load()).await;\nmatch t {\n    Ok(r) => r,\n    Err(_) => \
                     Err(Error::Timeout),\n}",
                    "4:14",
                ),
            ]
        {
            let source_text = subject(body);
            assert_eq!(
                obligations_of(&source_text),
                ["direct Error::Timeout"],
                "{body}"
            );
            assert_eq!(sites_of(&source_text), [expected], "{body}");
        }
    }

    #[test]
    fn bindings_of_values_that_are_always_ok_are_no_sites() {
        for (body, expected) in [
            ("let r = Ok(1);\nr?;\nOk(())", vec![]),
            (
                "let r: Result<u8, Inner> = Result::Ok(1);\nr?;\nOk(())",
                vec![],
            ),
            ("let r = { let n = len(); Ok(n) };\nr?;\nOk(())", vec![]),
            (
                "let r = if a { Ok(1) } else if b { return Err(Error::A) } else { Ok(2) \
                 };\nr?;\nOk(())",
                vec!["direct Error::A"],
            ),
            (
                "let r = match x { Some(v) => Ok(v), None => panic!(\"none\") };\nr?;\nOk(())",
                vec![],
            ),
            (
                "let r = match x { Some(v) => unsafe { Ok(v) }, None => panic!(\"none\") \
                 };\nr?;\nOk(())",
                vec![],
            ),
            ("let r = Ok(1);\nr", vec![]),
            ("let r = Ok(1);\nr.context(\"c\")?;\nOk(())", vec![]),
            (
                "let r = Ok(1);\nlet r = load();\nr?;\nOk(())",
                vec!["forward load"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
        for body in [
            "let r = if a { Ok(1) } else { load() };\nr?;\nOk(())",
            "let r = if a { Ok(1) };\nr?;\nOk(())",
            "let mut r = Ok(1);\nr?;\nOk(())",
            "let r = Ok(1) else { return Ok(()); };\nr?;\nOk(())",
            "let r = match x { _ => return Ok(()) };\nr?;\nOk(())",
            "let r = if a { return Ok(()) } else { panic!(\"none\") };\nr?;\nOk(())",
            "let r = Err(Error::A);\nr?;\nOk(())",
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), Vec::<String>::new(), "{body}");
            assert_eq!(sites_of(&source_text), ["3:2"], "{body}");
        }
    }

    #[test]
    fn shadowed_operator_and_task_result_bindings_end_with_their_scope() {
        for (body, expected) in [
            (
                "let total = a + b;\nlet c = |total: u8| total;\nErr(total)",
                vec!["4:1 direct Error"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = \
                 h.await.unwrap();\nlet r = other();\nr",
                vec!["4:9 forward other"],
            ),
            (
                "let h = tokio::spawn(async move { load().await });\nlet r = \
                 h.await.unwrap();\nlet c = |r: u8| r;\nr",
                vec!["2:35 forward load"],
            ),
            (
                "let total = a + b;\nlet total = load();\nErr(total)",
                vec!["4:1 returned-from load Error"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(positioned_obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn plain_blocks_bound_with_let_run_in_place() {
        for (body, expected) in [
            ("let r = { load() };\nr?;\nOk(())", vec!["3:2 forward load"]),
            (
                "let r = { Err(Error::A) };\nr",
                vec!["2:11 direct Error::A"],
            ),
            (
                "let r = { if a { return Err(Error::A); } check()?; Ok(1) };\nr?;\nOk(())",
                vec!["2:25 direct Error::A", "2:49 forward check"],
            ),
            (
                "let r = { let key = key(); load(key) };\nreturn r;",
                vec!["2:28 forward load"],
            ),
            (
                "let r = { if a { load() } else { store() } };\nr?;\nOk(())",
                vec!["3:2 forward load", "3:2 forward store"],
            ),
            (
                "let r = unsafe { load() };\nr?;\nOk(())",
                vec!["3:2 forward load"],
            ),
            (
                "let r = { load() };\nlet r = other();\nr?;\nOk(())",
                vec!["4:2 forward other"],
            ),
            (
                "let r = { load() };\nif r.is_err() { return Ok(()); }\nOk(())",
                vec![],
            ),
            (
                "let mut r = async { load().await }.await;\nr?;\nOk(())",
                vec!["3:2 forward load"],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(positioned_obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
        for (body, expected) in [
            ("let mut r = { load() };\nr?;\nOk(())", "3:2"),
            ("let r = 'b: { load() };\nr?;\nOk(())", "3:2"),
            ("let r = { load() };\nr.context(\"c\")?;\nOk(())", "3:15"),
        ] {
            let source_text = subject(body);
            assert_eq!(obligations_of(&source_text), Vec::<String>::new(), "{body}");
            assert_eq!(sites_of(&source_text), [expected], "{body}");
        }
    }

    #[test]
    fn constructor_paths_bound_with_let_are_followed_as_closures() {
        for (body, expected) in [
            (
                "let f = Error::new;\nErr(f(\"x\"))",
                vec!["3:1 direct Error|Error::New|Error::new"],
            ),
            (
                "let f = Error::new;\nlet e = f(\"x\");\nErr(e)",
                vec!["4:1 direct Error|Error::New|Error::new"],
            ),
            (
                "let f = Error::new;\ndecode().map_err(f)",
                vec!["3:1 either decode Error|Error::New|Error::new"],
            ),
            (
                "let f = Error::new;\nfind().ok_or_else(|| f(\"x\"))?;\nOk(())",
                vec!["3:8 direct Error|Error::New|Error::new"],
            ),
            (
                "let f = Store::load;\nf(1)?;\nOk(())",
                vec!["3:5 forward Store::load"],
            ),
            (
                "let f = &Error::new;\nErr(f(\"x\"))",
                vec!["3:1 direct Error|Error::New|Error::new"],
            ),
            (
                "let f = Error::new;\nlet g = f;\nErr(g(\"x\"))",
                vec!["4:1 direct Error|Error::New|Error::new"],
            ),
            (
                "let f = Error::new;\nlet f = |e| other(e);\nErr(f(\"x\"))",
                vec!["4:1 helper-error f ?"],
            ),
            (
                "let f = Store::load;\nretry(f)?;\nOk(())",
                vec!["3:9 forward retry"],
            ),
            (
                "let f = Store::load;\nlet mut r = retry(f);\nr = retry(f);\nr?;\nOk(())",
                vec!["5:2 forward retry"],
            ),
            (
                "let f = Store::load;\ntokio::task::spawn_blocking(f).await??;\nOk(())",
                vec![
                    "3:38 forward Store::load",
                    "3:37 direct tokio::task::JoinError",
                ],
            ),
        ] {
            let source_text = subject(body);
            assert_eq!(positioned_obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
            assert_eq!(
                fn_path_binding_calls_of(&source_text),
                Vec::<String>::new(),
                "{body}"
            );
        }
        for (source_text, expected) in [
            (
                subject("let f = fs::read;\nf(1)?;\nOk(())"),
                "3:1 f fs::read",
            ),
            (subject("let f = parse;\nf(1)?;\nOk(())"), "3:1 f parse"),
            (
                subject("let f = Error::from;\nErr(f(e))"),
                "3:5 f Error::from",
            ),
            (subject("let f = Box::new;\nErr(f(e))"), "3:5 f Box::new"),
            (
                subject("let f = <T as Load>::load;\nf(1)?;\nOk(())"),
                "3:1 f <T as Load>::load",
            ),
            (
                "impl Store {\n    fn subject(&self) -> Result<(), Error> {\n        let f = \
                 Self::load;\n        f(self, 1)?;\n        Ok(())\n    }\n}"
                    .to_owned(),
                "4:9 f Self::load",
            ),
        ] {
            assert_eq!(
                fn_path_binding_calls_of(&source_text),
                [expected],
                "{source_text}"
            );
            assert_eq!(
                obligations_of(&source_text),
                Vec::<String>::new(),
                "{source_text}"
            );
        }
    }

    #[test]
    fn operator_errors_in_return_positions_build_the_fns_own_error() {
        for (body, expected) in [
            ("Err(a + b)", vec!["2:1 direct Error"]),
            (
                "if a { return Err(-b); }\nErr(!c)",
                vec!["2:15 direct Error", "3:1 direct Error"],
            ),
            (
                "let total = a + b;\nreturn Err(total);",
                vec!["3:8 direct Error"],
            ),
            ("async { Err(a + b) }.await", vec!["2:9 direct Error"]),
            (
                "return async { Err(a + b) }.await;",
                vec!["2:16 direct Error"],
            ),
            (
                "match x { Some(v) => Ok(v), None => Err(a + b) }",
                vec!["2:37 direct Error"],
            ),
            ("Err(a + b).map(f)", vec!["2:1 direct Error"]),
        ] {
            let source_text = subject(body);
            assert_eq!(positioned_obligations_of(&source_text), expected, "{body}");
            assert_eq!(sites_of(&source_text), Vec::<String>::new(), "{body}");
        }
        for (source_text, expected) in [
            (subject("Err(a + b)?;\nOk(())"), vec!["2:1"]),
            (subject("Err((a + b).into())"), vec!["2:1"]),
            (subject("Err(*e)"), vec!["2:1"]),
            (subject("let mut total = a + b;\nErr(total)"), vec!["3:1"]),
            (
                subject("let total = a + b;\nErr(total)?;\nOk(())"),
                vec!["3:1"],
            ),
            (subject("let f = || Err(a + b);\nf()"), vec!["2:12"]),
            (subject("run(|| Err(a + b))?;\nOk(())"), vec!["2:8"]),
            (
                subject("let h = tokio::spawn(async move { Err(a + b) });\nh.await?"),
                vec!["2:35"],
            ),
            (
                "fn subject() -> Result<(), impl Debug> {\n    Err(a + b)\n}".to_owned(),
                vec!["2:5"],
            ),
        ] {
            assert!(
                !obligations_of(&source_text).contains(&"direct Error".to_owned()),
                "{source_text}"
            );
            assert_eq!(sites_of(&source_text), expected, "{source_text}");
        }
        assert_eq!(obligations_of(&subject("Err(-1)")), Vec::<String>::new());
        assert_eq!(sites_of(&subject("Err(-1)")), Vec::<String>::new());
    }

    /// # Returns
    ///
    /// `callee_path` as `<path> <form>`, followed by ` rooted` if it is rooted.
    fn formed(callee_path: &CalleePath) -> String {
        let rooted = if callee_path.is_rooted { " rooted" } else { "" };
        format!("{} {:?}{rooted}", callee_path.path, callee_path.form)
    }

    /// # Returns
    ///
    /// The spellings of the callee of each obligation of the fn `subject` in `source_text`, as
    /// [`formed`] gives them, joined with `|`.
    fn callee_forms_of(source_text: &str) -> Vec<String> {
        facts_of(source_text)
            .obligations
            .iter()
            .filter_map(|obligation| obligation.kind.callee())
            .map(|callee| {
                callee
                    .paths()
                    .iter()
                    .map(formed)
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }

    #[test]
    fn path_calls_macros_and_callable_parameters_have_their_forms() {
        let source_text = concat!(
            "fn subject<T: Make>(cb: impl Fn() -> Result<(), Error>) -> Result<(), Error> {\n",
            "    Storage::load()?;\n",
            "    load()?;\n",
            "    crate::storage::load()?;\n",
            "    super::load()?;\n",
            "    self::load()?;\n",
            "    ::std::fs::read(p)?;\n",
            "    T::make()?;\n",
            "    T::Codec::decode(b)?;\n",
            "    <T>::build()?;\n",
            "    <T as Make>::make()?;\n",
            "    write!(out, \"x\")?;\n",
            "    cb()?;\n",
            "    Ok(())\n",
            "}\n",
        );
        assert_eq!(
            callee_forms_of(source_text),
            [
                "Storage::load Path",
                "load Path",
                "storage::load Path rooted",
                "load Path rooted",
                "load Path",
                "std::fs::read Path rooted",
                "make Generic",
                "T::Codec::decode Generic",
                "build Generic",
                "Make::make Path",
                "write! Path",
                "cb Local",
            ]
        );
    }

    #[test]
    fn method_calls_have_the_form_of_their_receiver() {
        let in_impl = |defines_method: bool, body: &str| {
            let own_method = if defines_method {
                "    fn send(&self) -> Result<(), Error> { Ok(()) }\n"
            } else {
                ""
            };
            format!(
                "impl Client {{\n{own_method}    fn subject(&self) -> Result<(), Error> \
                 {{\n{body}\n}}\n}}\n"
            )
        };
        for (defines_method, body, expected) in [
            (true, "self.send()", "send OwnMethod"),
            (true, "(self).send()", "send OwnMethod"),
            (false, "self.send()", "send SelfMethod"),
            (true, "self.inner.send()", "send Method"),
            (false, "client.send()", "send Method"),
            (
                false,
                "self.collection.find(f).with_options(o)",
                "with_options Method|find Method",
            ),
            (
                false,
                "sqlx::query_as(SQL).bind(x).fetch_one(&self.pool)",
                "QueryAs::fetch_one Path|bind Method",
            ),
        ] {
            assert_eq!(
                callee_forms_of(&in_impl(defines_method, body)),
                [expected],
                "`{body}`"
            );
        }
    }

    #[test]
    fn nested_callees_and_bound_fn_paths_keep_their_forms() {
        let source_text = subject(concat!(
            "let task = async { self.store.load().await?; Ok::<_, Error>(()) };\n",
            "let fetch = crate::store::fetch;\n",
            "fetch(1);\n",
            "Ok(())",
        ));
        let mut nested: Vec<String> = facts_of(&source_text)
            .nested_callees
            .iter()
            .map(formed)
            .collect();
        nested.sort();
        assert_eq!(nested, ["load Method", "store::fetch Path rooted"]);
    }

    #[test]
    fn closure_mappers_with_more_than_one_target_map_in_several_ways() {
        for (body, expected) in [
            (
                "load().map_err(|e| {\nif c(&e) {\nreturn Error::A;\n}\nError::B\n})?;\nOk(())",
                "forward load several Error::B,Error::A",
            ),
            (
                "load().map_err(|e| match e.kind() {\nKind::A => Error::A,\n_ => Error::B,\n})",
                "forward load several Error::A,Error::B",
            ),
            (
                "load().map_err(|e| if c(&e) { Error::A } else { e.into() })",
                "forward load several Error::A+?",
            ),
            (
                "load().map_err(|e| if c(&e) { Error::A } else { e })",
                "forward load several Error::A+?",
            ),
            (
                "load().map_err(|e| if c(&e) { Error::A } else { other::convert(e) })",
                "forward load several Error::A+?",
            ),
            (
                "load().map_err(|e| if c(&e) { Error::A } else { \"failed\".to_owned() })",
                "forward load several Error::A+?",
            ),
            (
                "load().map_err(|e| {\nif c(&e) {\nreturn e.into();\n}\nError::A\n})",
                "forward load several Error::A+?",
            ),
            (
                "load().map_err(|e| {\nif c(&e) {\nreturn Error::A;\n}\ne.into()\n})",
                "forward load several Error::A+?",
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), [expected], "`{body}`");
        }
    }

    #[test]
    fn closure_mappers_with_one_target_keep_their_mapping() {
        for (body, expected) in [
            (
                "load().map_err(|e| {\nif c(&e) {\nreturn Error::A(1);\n}\nError::A(2)\n})",
                "either load Error::A",
            ),
            (
                "load().map_err(|e| match e.kind() {\nKind::A => Error::A,\n_ => \
                 unreachable!(),\n})",
                "either load Error::A",
            ),
            (
                "load().map_err(|e| {\nif c(&e) {\npanic!(\"bad\")\n}\nError::A\n})",
                "either load Error::A",
            ),
            ("load().map_err(|e| e.into())", "forward load as Error"),
            ("load().map_err(|e| e)", "forward load"),
            (
                "load().map_err(|e| match e.kind() {\nKind::A => e.into(),\n_ => \
                 unreachable!(),\n})",
                "forward load as Error",
            ),
            (
                "load().map_err(|e| match e {\nInner::Io(e) => e.into(),\n_ => unreachable!(),\n})",
                "either-unknown load",
            ),
        ] {
            assert_eq!(obligations_of(&subject(body)), [expected], "`{body}`");
        }
    }

    #[test]
    fn mapper_fns_and_let_closures_with_more_than_one_target_map_in_several_ways() {
        let classify = "fn classify(e: Inner) -> Error {\n    if c(&e) {\n        return \
                        Error::A;\n    }\n    Error::B\n}\n";
        for body in [
            "load().map_err(classify)",
            "match load() {\nOk(()) => Ok(()),\nErr(e) => Err(classify(e)),\n}",
            "let Err(e) = load() else {\nreturn Ok(());\n};\nErr(classify(e))",
        ] {
            assert_eq!(
                obligations_of(&format!("{classify}{}", subject(body))),
                ["forward load several Error::B,Error::A"],
                "`{body}`"
            );
        }
        let let_closure = subject(
            "let to_error = |e: Inner| {\nif c(&e) {\nreturn \
             Error::A;\n}\nError::B\n};\nload().map_err(to_error)",
        );
        assert_eq!(
            obligations_of(&let_closure),
            ["forward load several Error::B,Error::A"]
        );
        let methods = concat!(
            "impl S {\n",
            "    fn classify(&self, e: Inner) -> Error {\n",
            "        if c(&e) { Error::A } else { Error::B }\n",
            "    }\n",
            "    fn subject(&self) -> Result<(), Error> {\n",
            "        load().map_err(Self::classify)?;\n",
            "        match store() {\n",
            "            Ok(()) => Ok(()),\n",
            "            Err(e) => Err(self.classify(e)),\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        assert_eq!(
            obligations_of(methods),
            [
                "forward load several Error::A,Error::B",
                "forward store several Error::A,Error::B"
            ]
        );
    }

    #[test]
    fn errors_mapped_by_a_multi_target_mapper_leave_in_several_ways() {
        let to_error =
            "fn to_error(e: Inner) -> Error {\n    if e.is_a() { Error::A } else { Error::B }\n}\n";
        let unwrapped = subject(
            "retry(|| {\nif id == 0 {\nreturn \
             Err(Inner::Empty);\n}\nload(id)\n})\n.map_err(to_error)",
        );
        assert_eq!(
            obligations_of(&format!("{to_error}{unwrapped}")),
            [
                "forward retry several Error::A,Error::B",
                "direct Inner::Empty several Error::A,Error::B",
                "forward load several Error::A,Error::B"
            ]
        );
        let joined = subject(
            "let handle = tokio::spawn(async { work() });\nhandle.await.map_err(|e| if \
             e.is_panic() { Error::Panicked } else { Error::Cancelled })?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&joined),
            ["direct tokio::task::JoinError several Error::Panicked,Error::Cancelled"]
        );
        let bound = subject(
            "let result = load().map_err(|e| if e.a() { Error::A } else { e });\nresult?;\nOk(())",
        );
        assert_eq!(obligations_of(&bound), ["forward load several Error::A+?"]);
        let catch_all = subject(
            "match load() {\nErr(e) if e.is_retryable() => Ok(()),\nresult => result.map_err(|e| \
             if e.a() { Error::A } else { Error::B }),\n}",
        );
        assert_eq!(
            obligations_of(&catch_all),
            ["forward load several Error::A,Error::B"]
        );
        let value = subject("x.map_err(|e| if e.a() { Error::A } else { Error::B })?;\nOk(())");
        assert_eq!(
            obligations_of(&value),
            ["direct Error::A", "direct Error::B"]
        );
        assert_eq!(sites_of(&value), Vec::<String>::new());
        let value_passed_on = subject("x.map_err(|e| if e.a() { Error::A } else { e })?;\nOk(())");
        assert_eq!(obligations_of(&value_passed_on), ["direct Error::A"]);
        assert_ne!(sites_of(&value_passed_on), Vec::<String>::new());
    }

    #[test]
    fn errors_mapped_by_a_multi_target_mapper_convert_where_the_fn_converts_them() {
        let conversion =
            "impl From<Inner> for Error {\n    fn from(error: Inner) -> Self {\n        \
             Self::Inner(error)\n    }\n}\n";
        let classify =
            "fn classify(e: Raw) -> Inner {\n    if c(&e) { Inner::A } else { Inner::B }\n}\n";
        let converted = "several Inner::A|Error::Inner,Inner::B|Error::Inner";
        let forwarded =
            subject("load().map_err(|e| if c(&e) { Inner::A } else { Inner::B })?;\nOk(())");
        assert_eq!(
            obligations_of(&format!("{conversion}{forwarded}")),
            [format!("forward load {converted}")]
        );
        let joined = subject(
            "let handle = tokio::spawn(async { work() });\nhandle.await.map_err(|e| if c(&e) { \
             Inner::A } else { Inner::B })?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&format!("{conversion}{joined}")),
            [format!("direct tokio::task::JoinError {converted}")]
        );
        let arm =
            subject("match load() {\nOk(()) => Ok(()),\nErr(e) => Err(classify(e).into()),\n}");
        assert_eq!(
            obligations_of(&format!("{conversion}{classify}{arm}")),
            [format!("forward load {converted}")]
        );
        let tail = subject("load().map_err(|e| if c(&e) { Inner::A } else { Inner::B })");
        assert_eq!(
            obligations_of(&format!("{conversion}{tail}")),
            ["forward load several Inner::A,Inner::B"]
        );
        let anyhow_fn = "fn subject() -> anyhow::Result<()> {\nload().map_err(|e| if c(&e) { \
                         Inner::A } else { Inner::B })?;\nOk(())\n}\n";
        assert_eq!(
            obligations_of(&format!("{conversion}{anyhow_fn}")),
            ["forward load several Inner::A,Inner::B"]
        );
    }

    #[test]
    fn helpers_factories_and_builders_keep_their_rules_beside_multi_target_mappers() {
        let pass_through =
            "fn classify(error: DbError) -> DbError {\n    if large(&error) {\n        return \
             DbError::PayloadRejected;\n    }\n    error\n}\n";
        assert_eq!(
            obligations_of(&format!(
                "{pass_through}{}",
                subject("insert(row).map_err(classify)")
            )),
            ["forward insert", "direct DbError::PayloadRejected"]
        );
        let factory =
            subject("let fail = || {\nif x {\nreturn Error::A;\n}\nError::B\n};\nErr(fail())");
        assert_eq!(obligations_of(&factory), ["direct Error::B"]);
        for body in [
            "lookup(k).ok_or_else(|| if c { Error::A } else { Error::B })?;\nOk(())",
            "lookup(k).ok_or_else(|| {\nif c {\nreturn Error::C;\n}\nif d { Error::A } else { \
             Error::B }\n})?;\nOk(())",
        ] {
            assert_eq!(
                obligations_of(&subject(body)),
                ["direct Error::A", "direct Error::B"],
                "`{body}`"
            );
        }
    }

    #[test]
    fn whole_value_arm_bindings_under_a_context_forward_the_matched_call() {
        let source_text = subject(
            "match load() {\nErr(e) if e.is_retryable() => Ok(()),\nresult => \
             result.context(\"c\"),\n}",
        );
        assert_eq!(obligations_of(&source_text), ["forward load in context"]);
    }

    #[test]
    fn mapper_fns_leave_out_diverging_values_and_outer_several_ways_replace_inner_mappings() {
        let classify = "fn classify(e: Inner) -> Error {\n    match e.kind() {\n        Kind::A \
                        => Error::A,\n        _ => unreachable!(),\n    }\n}\n";
        assert_eq!(
            obligations_of(&format!(
                "{classify}{}",
                subject("load().map_err(classify)")
            )),
            ["either load Error::A"]
        );
        let nested = subject(
            "outer(|| inner(|| load()).map_err(Error::Io)).map_err(|e| if e.a() { Error::A } else \
             { Error::B })?;\nOk(())",
        );
        assert_eq!(
            obligations_of(&nested),
            [
                "forward outer several Error::A,Error::B",
                "forward inner several Error::A,Error::B",
                "forward load several Error::A,Error::B"
            ]
        );
    }
}
