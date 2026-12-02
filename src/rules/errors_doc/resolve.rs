//! The resolution of the paths that calls and bullets name through the `use` items and the items in
//! scope, and the rules that decide when a bullet's path documents a call.

use syn::visit::Visit;

use crate::rules::errors_doc::body::CallForm;
use crate::rules::errors_doc::body::CalleePath;
use crate::rules::errors_doc::file_index::Binding;
use crate::rules::errors_doc::file_index::FileIndex;
use crate::rules::errors_doc::file_index::ModuleScope;
use crate::rules::errors_doc::file_index::PathAnchor;
use crate::rules::errors_doc::items::FnItem;
use crate::rules::errors_doc::symbol::QualifierLinks;
use crate::syntax::symbol_path::SymbolPath;
use crate::syntax::symbol_path::WrittenPath;

/// What a path names once it is resolved.
#[derive(Debug)]
pub enum Target {
    /// A fn of the scanned fn's own type, named by the path's last segment: `Self::name`, or a path
    /// through the impl's self type or the implemented or enclosing trait.
    Own,

    /// A path through the `use` items and the declared items in scope.
    Full {
        path: SymbolPath,

        /// Where the path starts: [`PathAnchor::Rooted`] if it is written with `::`, `crate` or
        /// `super`, or imported by a `use` item that starts with `::` or `crate`, and
        /// [`PathAnchor::Relative`] if it names an item the module declares, or is imported by a
        /// `use` item that starts with `self`, `super` or a module the module declares.
        anchor: PathAnchor,
    },

    /// A path whose first segment nothing in scope binds, as written, such as one from a glob
    /// import, the prelude or a type parameter.
    Unresolved(SymbolPath),
}

impl Target {
    /// # Returns
    ///
    /// The full path of the target with its anchor, an unresolved path as written and without an
    /// anchor, or [`None`] for `Own`.
    const fn full_path(&self) -> Option<(&SymbolPath, PathAnchor)> {
        match self {
            Self::Full { path, anchor } => Some((path, *anchor)),
            Self::Unresolved(path) => Some((path, PathAnchor::Unanchored)),
            Self::Own => None,
        }
    }
}

/// A callee with what its path resolves to.
///
/// # Type Parameters
///
/// * `'callee` - The lifetime of the callee.
#[derive(Debug)]
pub struct ResolvedCallee<'callee> {
    pub callee: &'callee CalleePath,
    pub target: Target,
}

/// A bullet's path with what it resolves to.
///
/// # Type Parameters
///
/// * `'path` - The lifetime of the path.
#[derive(Debug)]
pub struct ResolvedPath<'path> {
    pub path: &'path SymbolPath,
    pub target: Target,
}

impl ResolvedPath<'_> {
    /// Decides whether two bullets' paths name the same callee: both resolve to `Own` with equal
    /// last segments, or each resolves to a full path, or doesn't resolve, and they are equal as
    /// [`full_paths_equal`] compares them, with an unresolved path as written and without an
    /// anchor.
    ///
    /// # Returns
    ///
    /// Whether `self` and `other` name the same callee.
    pub fn names_same_callee(&self, other: &Self) -> bool {
        match (&self.target, &other.target) {
            (Target::Own, Target::Own) => self.path.last() == other.path.last(),
            _ => self
                .target
                .full_path()
                .zip(other.target.full_path())
                .is_some_and(|(self_full, other_full)| full_paths_equal(self_full, other_full)),
        }
    }
}

/// Resolves the paths of one fn's calls and bullets through the names in scope: the fn body's own
/// `use` items and items, then those of the fn's module, then those of each enclosing module that a
/// `use super::*;` item makes visible.
///
/// # Type Parameters
///
/// * `'resolver` - The lifetime of the file index and the fn.
/// * `'ast` - The lifetime of the syntax tree the fn is in.
pub struct PathResolver<'resolver, 'ast> {
    file_index: &'resolver FileIndex<'ast>,
    fn_item: &'resolver FnItem<'ast>,

    /// The names that the `use` items and the items of the fn body bind, outside nested items.
    body_scope: ModuleScope,

    /// The impl's self type.
    self_type: Option<OwnTypePath>,

    /// The implemented or enclosing trait.
    trait_target: Option<OwnTypePath>,
}

impl<'resolver, 'ast> PathResolver<'resolver, 'ast> {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The resolver of the paths of `fn_item`, a fn of the file that `file_index` indexes.
    pub fn new(file_index: &'resolver FileIndex<'ast>, fn_item: &'resolver FnItem<'ast>) -> Self {
        let mut body_items = BodyItems::default();
        if let Some(block) = fn_item.block {
            body_items.visit_block(block);
        }
        let mut resolver = Self {
            file_index,
            fn_item,
            body_scope: body_items.scope,
            self_type: None,
            trait_target: None,
        };
        let resolve_written = |written_path: &WrittenPath| OwnTypePath {
            written: written_path.path.clone(),
            target: resolver.resolve_in_scope(&written_path.path, written_path.is_rooted),
        };
        let self_type = fn_item.self_type_path.as_ref().map(resolve_written);
        let trait_target = fn_item.trait_path.as_ref().map(resolve_written);
        resolver.self_type = self_type;
        resolver.trait_target = trait_target;
        resolver
    }

    /// Resolves `path`, which is rooted if `is_rooted` is set:
    ///
    /// 1. A two-segment `Self::name` in an associated fn is `Own`. Any other path through `Self` is
    ///    unresolved.
    /// 2. A rooted path is `Full` as written.
    /// 3. A path whose first segment a `use` item imports is the imported path followed by the
    ///    rest, and one whose first segment the module declares is `Full` relative to the module.
    /// 4. Any other path, or one whose first segment is bound twice, is unresolved.
    /// 5. A path whose parent names the impl's self type or the implemented or enclosing trait is
    ///    `Own`: its resolved parent equals theirs, as [`full_paths_equal`] compares them, or, if
    ///    theirs is unresolved, its written parent is theirs as written.
    ///
    /// # Returns
    ///
    /// What `path` resolves to.
    pub fn resolve(&self, path: &SymbolPath, is_rooted: bool) -> Target {
        let target = self.resolve_in_scope(path, is_rooted);
        if self.names_own_type(path, &target) {
            Target::Own
        } else {
            target
        }
    }

    /// # Returns
    ///
    /// What the path of `callee` resolves to, as [`Self::resolve`] resolves it, for a call written
    /// as a path. The path of any other call is unresolved.
    pub fn resolve_callee(&self, callee: &CalleePath) -> Target {
        match callee.form {
            CallForm::Path => self.resolve(&callee.path, callee.is_rooted),
            CallForm::Generic
            | CallForm::Method
            | CallForm::SelfMethod
            | CallForm::OwnMethod
            | CallForm::Local => Target::Unresolved(callee.path.clone()),
        }
    }

    /// Decides whether `bullet` documents `fact` in the first pass. Their last segments must be
    /// equal, and then:
    ///
    /// * A method call on another receiver, or on `self` of a method that the file doesn't define
    ///   for the fn's own type, needs a qualified bullet, whose qualifier isn't checked.
    /// * A method call on `self` of a method that the file defines for the fn's own type needs a
    ///   bullet that resolves to `Own`, or one whose parent is unresolved and whose qualifier is a
    ///   name of `Self`.
    /// * A path call that resolves needs a bullet that resolves to the same `Own`, or to a `Full`
    ///   equal to it as [`full_paths_equal`] compares them. An unresolved bullet counts as `Full`
    ///   as written.
    /// * Any other call, a path call that doesn't resolve, a `Generic` or a `Local`, is matched as
    ///   [`Self::matches_unresolved`] describes.
    ///
    /// # Returns
    ///
    /// Whether `bullet` documents `fact`.
    pub fn matches_call(&self, fact: &ResolvedCallee<'_>, bullet: &ResolvedPath<'_>) -> bool {
        if fact.callee.path.last() != bullet.path.last() {
            return false;
        }
        match (fact.callee.form, &fact.target) {
            (CallForm::Method | CallForm::SelfMethod, _) => bullet.path.len() > 1,
            (CallForm::OwnMethod, _) => match &bullet.target {
                Target::Own => true,
                Target::Unresolved(path) => path
                    .qualifier()
                    .is_some_and(|qualifier| self.fn_item.scope.is_self_name(qualifier)),
                Target::Full { .. } => false,
            },
            (CallForm::Path, Target::Own) => matches!(bullet.target, Target::Own),
            (CallForm::Path, Target::Full { path, anchor }) => match &bullet.target {
                Target::Own => false,
                Target::Full {
                    path: bullet_path,
                    anchor: bullet_anchor,
                } => full_paths_equal((path, *anchor), (bullet_path, *bullet_anchor)),
                Target::Unresolved(bullet_path) => {
                    full_paths_equal((path, *anchor), (bullet_path, PathAnchor::Unanchored))
                }
            },
            _ => self.matches_unresolved(fact.callee, bullet),
        }
    }

    /// Decides whether `bullet` documents `fact` in the second pass, which pairs the facts and
    /// bullets that the first pass leaves unpaired: `fact` is a call written as a path or through a
    /// type parameter, their last segments are equal, both are qualified as written, their
    /// qualifiers differ, and `qualifier_links` links them.
    ///
    /// # Returns
    ///
    /// Whether `bullet` documents `fact`.
    pub fn matches_linked(
        fact: &ResolvedCallee<'_>,
        bullet: &ResolvedPath<'_>,
        qualifier_links: &QualifierLinks,
    ) -> bool {
        matches!(fact.callee.form, CallForm::Path | CallForm::Generic)
            && fact.callee.path.last() == bullet.path.last()
            && fact
                .callee
                .path
                .qualifier()
                .zip(bullet.path.qualifier())
                .is_some_and(|(fact_qualifier, doc_qualifier)| {
                    fact_qualifier != doc_qualifier
                        && qualifier_links.are_linked(fact_qualifier, doc_qualifier)
                })
    }

    /// Matches a call whose path isn't resolved with `bullet`, whose last segment is equal: a
    /// one-segment call matches any bullet, and a qualified call matches a bullet whose full path,
    /// or written path if it doesn't resolve to one, has an equal qualifier, or one that is also a
    /// name of `Self`.
    ///
    /// # Returns
    ///
    /// Whether `bullet` documents `callee`.
    fn matches_unresolved(&self, callee: &CalleePath, bullet: &ResolvedPath<'_>) -> bool {
        let Some(fact_qualifier) = callee.path.qualifier() else {
            return true;
        };
        let bullet_path = match &bullet.target {
            Target::Full { path, .. } | Target::Unresolved(path) => path,
            Target::Own => bullet.path,
        };
        let scope = &self.fn_item.scope;
        bullet_path.qualifier().is_some_and(|doc_qualifier| {
            doc_qualifier == fact_qualifier
                || (scope.is_self_name(doc_qualifier) && scope.is_self_name(fact_qualifier))
        })
    }

    /// Resolves `path` through the names in scope, by the rules 1 to 4 of [`Self::resolve`].
    ///
    /// # Returns
    ///
    /// What `path` resolves to.
    fn resolve_in_scope(&self, path: &SymbolPath, is_rooted: bool) -> Target {
        if path.first() == "Self" {
            return if path.len() == 2 && self.fn_item.is_associated {
                Target::Own
            } else {
                Target::Unresolved(path.clone())
            };
        }
        if is_rooted {
            return Target::Full {
                path: path.clone(),
                anchor: PathAnchor::Rooted,
            };
        }
        let Some((scope, binding)) = self.lookup(path.first()) else {
            return Target::Unresolved(path.clone());
        };
        match binding {
            Binding::Import {
                path: imported,
                anchor,
            } => {
                let starts_at_declared =
                    matches!(scope.binding(imported.first()), Some(Binding::Declared));
                let anchor = match anchor {
                    PathAnchor::Unanchored if starts_at_declared => PathAnchor::Relative,
                    _ => *anchor,
                };
                Target::Full {
                    path: path.with_first_replaced(imported),
                    anchor,
                }
            }
            Binding::Declared => Target::Full {
                path: path.clone(),
                anchor: PathAnchor::Relative,
            },
            Binding::Ambiguous => Target::Unresolved(path.clone()),
        }
    }

    /// Finds the innermost binding of `name`: in the fn body, then in the fn's module, then in each
    /// enclosing module while the module inside it makes it visible with `use super::*;`.
    ///
    /// # Returns
    ///
    /// A tuple containing:
    ///
    /// * The scope that binds `name`.
    /// * The binding.
    ///
    /// Or [`None`] if no scope in reach binds `name`.
    fn lookup(&self, name: &str) -> Option<(&ModuleScope, &Binding)> {
        if let Some(binding) = self.body_scope.binding(name) {
            return Some((&self.body_scope, binding));
        }
        let mut module_path: &[String] = &self.fn_item.module_path;
        loop {
            let scope = self.file_index.module_scope(module_path)?;
            if let Some(binding) = scope.binding(name) {
                return Some((scope, binding));
            }
            if !scope.inherits_parent() {
                return None;
            }
            module_path = module_path.split_last()?.1;
        }
    }

    /// Decides whether `path`, which resolves to `target`, names a fn of the fn's own type by rule
    /// 5 of [`Self::resolve`].
    ///
    /// # Returns
    ///
    /// Whether it does.
    fn names_own_type(&self, path: &SymbolPath, target: &Target) -> bool {
        let Some(written_parent) = path.parent() else {
            return false;
        };
        [&self.self_type, &self.trait_target]
            .into_iter()
            .flatten()
            .any(|own_type| match (target, &own_type.target) {
                (
                    Target::Full {
                        path: full_path,
                        anchor,
                    },
                    Target::Full {
                        path: own_path,
                        anchor: own_anchor,
                    },
                ) => full_path.parent().is_some_and(|full_parent| {
                    full_paths_equal((&full_parent, *anchor), (own_path, *own_anchor))
                }),
                (Target::Full { anchor, .. }, Target::Unresolved(_)) => {
                    written_parent == own_type.written
                        || (*anchor == PathAnchor::Rooted
                            && written_parent.is_inside_modules(&own_type.written))
                }
                (Target::Unresolved(_), Target::Unresolved(_)) => {
                    written_parent == own_type.written
                }
                _ => false,
            })
    }
}

/// The impl's self type or the implemented or enclosing trait of a fn, through which a path names a
/// fn of the fn's own type.
struct OwnTypePath {
    /// The path as written.
    written: SymbolPath,

    /// What the path resolves to.
    target: Target,
}

/// Collects the `use` items and the items of a fn body, outside nested items, into one scope.
#[derive(Default)]
struct BodyItems {
    scope: ModuleScope,
}

impl<'ast> Visit<'ast> for BodyItems {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.scope.add_item(item);
    }
}

/// Two full paths, each with its anchor, are equal when the paths are equal, or when one is rooted,
/// the other is relative to the module, and the rooted path is the relative one inside modules, as
/// [`SymbolPath::is_inside_modules`] decides, since the linter doesn't know the module's own path.
///
/// # Returns
///
/// Whether `left` and `right` are equal.
fn full_paths_equal(
    (left_path, left_anchor): (&SymbolPath, PathAnchor),
    (right_path, right_anchor): (&SymbolPath, PathAnchor),
) -> bool {
    left_path == right_path
        || match (left_anchor, right_anchor) {
            (PathAnchor::Rooted, PathAnchor::Relative) => left_path.is_inside_modules(right_path),
            (PathAnchor::Relative, PathAnchor::Rooted) => right_path.is_inside_modules(left_path),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::errors_doc::items;

    const IMPORTS: &str = concat!(
        "use spider_core::JobState;\n",
        "use crate::storage;\n",
        "use super::db::Pool;\n",
        "use crate::glob::*;\n",
        "use a::Twice;\n",
        "use b::Twice;\n",
        "mod sibling;\n",
        "use sibling::Cache;\n",
        "fn check() {}\n",
    );

    /// Runs `check` with the resolver of the fn named `subject` in `source_text`.
    ///
    /// # Panics
    ///
    /// Panics if `source_text` doesn't parse or has no `Result` fn named `subject`.
    fn with_resolver(source_text: &str, check: impl FnOnce(&PathResolver<'_, '_>)) {
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let fn_item = items::collect(&syntax_tree, false)
            .into_iter()
            .find(|fn_item| fn_item.name == "subject")
            .expect("a `Result` fn named `subject`");
        check(&PathResolver::new(&file_index, &fn_item));
    }

    /// # Returns
    ///
    /// `target` as `own`, `full <path>` followed by ` rooted` or ` relative` if it is, or
    /// `unresolved <path>`.
    fn shown(target: &Target) -> String {
        match target {
            Target::Own => "own".to_owned(),
            Target::Full { path, anchor } => {
                let anchor = match anchor {
                    PathAnchor::Rooted => " rooted",
                    PathAnchor::Relative => " relative",
                    PathAnchor::Unanchored => "",
                };
                format!("full {path}{anchor}")
            }
            Target::Unresolved(path) => format!("unresolved {path}"),
        }
    }

    /// # Returns
    ///
    /// What the doc text `text` resolves to with `resolver`, as [`shown`] gives it.
    fn resolved(resolver: &PathResolver<'_, '_>, text: &str) -> String {
        let written_path = WrittenPath::parse(text).expect("valid path");
        shown(&resolver.resolve(&written_path.path, written_path.is_rooted))
    }

    /// # Returns
    ///
    /// The callee of the path written `text`, called as `form`, with its rootedness as written.
    ///
    /// # Panics
    ///
    /// Panics if `text` isn't a valid path.
    fn callee(text: &str, form: CallForm) -> CalleePath {
        let written_path = WrittenPath::parse(text).expect("valid path");
        CalleePath {
            path: written_path.path,
            form,
            is_rooted: written_path.is_rooted,
        }
    }

    /// # Returns
    ///
    /// Whether the bullet written `bullet` documents the call to `call` of `form` with `resolver`
    /// in the first pass.
    fn documents(
        resolver: &PathResolver<'_, '_>,
        call: &str,
        form: CallForm,
        bullet: &str,
    ) -> bool {
        let callee = callee(call, form);
        let fact = ResolvedCallee {
            target: resolver.resolve_callee(&callee),
            callee: &callee,
        };
        let written_path = WrittenPath::parse(bullet).expect("valid path");
        let documented = ResolvedPath {
            path: &written_path.path,
            target: resolver.resolve(&written_path.path, written_path.is_rooted),
        };
        resolver.matches_call(&fact, &documented)
    }

    #[test]
    fn paths_resolve_through_imports_and_declared_items() {
        let source_text = format!("{IMPORTS}fn subject() -> Result<(), E> {{ Ok(()) }}\n");
        with_resolver(&source_text, |resolver| {
            for (text, expected) in [
                ("JobState::try_from", "full spider_core::JobState::try_from"),
                (
                    "spider_core::JobState::try_from",
                    "unresolved spider_core::JobState::try_from",
                ),
                (
                    "storage::JobState::try_from",
                    "full storage::JobState::try_from rooted",
                ),
                ("crate::storage::load", "full storage::load rooted"),
                ("super::load", "full load rooted"),
                ("::std::fs::read", "full std::fs::read rooted"),
                ("self::check", "full check relative"),
                ("check", "full check relative"),
                ("Pool::get", "full db::Pool::get relative"),
                ("Cache::load", "full sibling::Cache::load relative"),
                ("Twice::new", "unresolved Twice::new"),
                ("load_all", "unresolved load_all"),
                ("String::from_utf8", "unresolved String::from_utf8"),
                ("write!", "unresolved write!"),
                ("Self::load", "unresolved Self::load"),
            ] {
                assert_eq!(resolved(resolver, text), expected, "`{text}`");
            }
        });
    }

    #[test]
    fn self_paths_and_paths_through_the_own_type_resolve_to_own_fns() {
        let source_text = concat!(
            "use crate::store::Loader;\n",
            "use crate::store::Store;\n",
            "impl Loader for Store {\n",
            "    fn subject(&self) -> Result<(), E> { Ok(()) }\n",
            "}\n",
        );
        with_resolver(source_text, |resolver| {
            for (text, expected) in [
                ("Self::load", "own"),
                ("Store::load", "own"),
                ("crate::store::Store::load", "own"),
                ("Loader::prepare", "own"),
                ("store::Store::load", "unresolved store::Store::load"),
                ("Self::Inner::load", "unresolved Self::Inner::load"),
                ("Cache::load", "unresolved Cache::load"),
            ] {
                assert_eq!(resolved(resolver, text), expected, "`{text}`");
            }
        });
        let unresolved_type = concat!(
            "struct Declared;\n",
            "impl Store {\n",
            "    fn subject(&self) -> Result<(), E> { Ok(()) }\n",
            "}\n",
            "impl Declared {\n",
            "    fn other(&self) -> Result<(), E> { Ok(()) }\n",
            "}\n",
        );
        with_resolver(unresolved_type, |resolver| {
            for (text, expected) in [
                ("Store::load", "own"),
                ("crate::store::Store::load", "own"),
                (
                    "crate::store::Other::load",
                    "full store::Other::load rooted",
                ),
                ("other::Store::load", "unresolved other::Store::load"),
            ] {
                assert_eq!(resolved(resolver, text), expected, "`{text}`");
            }
        });
        let declared_type = concat!(
            "struct Store;\n",
            "impl Store {\n",
            "    fn subject(&self) -> Result<(), E> { Ok(()) }\n",
            "}\n",
        );
        with_resolver(declared_type, |resolver| {
            for (text, expected) in [
                ("Store::load", "own"),
                ("crate::db::Store::load", "own"),
                ("crate::db::Other::load", "full db::Other::load rooted"),
            ] {
                assert_eq!(resolved(resolver, text), expected, "`{text}`");
            }
        });
        with_resolver(
            "fn subject() -> Result<(), E> { Self::load() }\n",
            |resolver| assert_eq!(resolved(resolver, "Self::load"), "unresolved Self::load"),
        );
    }

    #[test]
    fn body_items_and_enclosing_modules_are_in_scope() {
        let source_text = concat!(
            "use crate::a::load;\n",
            "use crate::root::Root;\n",
            "mod inner {\n",
            "    use crate::b::load;\n",
            "    fn subject() -> Result<(), E> {\n",
            "        use crate::c::Local;\n",
            "        fn helper() {}\n",
            "        Ok(())\n",
            "    }\n",
            "}\n",
        );
        with_resolver(source_text, |resolver| {
            for (text, expected) in [
                ("load", "full b::load rooted"),
                ("Local::new", "full c::Local::new rooted"),
                ("helper", "full helper relative"),
                ("Root::new", "unresolved Root::new"),
            ] {
                assert_eq!(resolved(resolver, text), expected, "`{text}`");
            }
        });
        let inheriting = source_text.replace("    use crate::b::load;\n", "    use super::*;\n");
        with_resolver(&inheriting, |resolver| {
            assert_eq!(resolved(resolver, "load"), "full a::load rooted");
            assert_eq!(
                resolved(resolver, "Root::new"),
                "full root::Root::new rooted"
            );
        });
    }

    #[test]
    fn full_paths_are_equal_as_written_or_as_a_rooted_suffix_of_a_relative_path() {
        let equal = |left: &str, left_anchor: PathAnchor, right: &str, right_anchor: PathAnchor| {
            let left = SymbolPath::parse(left).expect("valid path");
            let right = SymbolPath::parse(right).expect("valid path");
            full_paths_equal((&left, left_anchor), (&right, right_anchor))
        };
        for (left, left_anchor, right, right_anchor, expected) in [
            (
                "a::load",
                PathAnchor::Unanchored,
                "a::load",
                PathAnchor::Rooted,
                true,
            ),
            (
                "db::store::load",
                PathAnchor::Rooted,
                "store::load",
                PathAnchor::Relative,
                true,
            ),
            (
                "load",
                PathAnchor::Relative,
                "store::load",
                PathAnchor::Rooted,
                true,
            ),
            (
                "store::load",
                PathAnchor::Unanchored,
                "load",
                PathAnchor::Relative,
                false,
            ),
            (
                "store::load",
                PathAnchor::Rooted,
                "load",
                PathAnchor::Rooted,
                false,
            ),
            (
                "other::load",
                PathAnchor::Rooted,
                "store::load",
                PathAnchor::Relative,
                false,
            ),
            (
                "storage::Storage::load",
                PathAnchor::Rooted,
                "load",
                PathAnchor::Relative,
                false,
            ),
        ] {
            assert_eq!(
                equal(left, left_anchor, right, right_anchor),
                expected,
                "`{left}` ({left_anchor:?}) and `{right}` ({right_anchor:?})"
            );
        }
    }

    #[test]
    fn calls_match_bullets_by_their_form() {
        let source_text = concat!(
            "use crate::storage::Storage;\n",
            "fn load() {}\n",
            "impl Client {\n",
            "    fn subject(&self) -> Result<(), E> { Ok(()) }\n",
            "}\n",
        );
        with_resolver(source_text, |resolver| {
            for (call, form, bullet, expected) in [
                ("load", CallForm::Method, "Store::load", true),
                ("load", CallForm::Method, "Self::load", true),
                ("load", CallForm::Method, "load", false),
                ("load", CallForm::Method, "Store::fetch", false),
                ("send", CallForm::SelfMethod, "Inner::send", true),
                ("send", CallForm::SelfMethod, "send", false),
                ("send", CallForm::OwnMethod, "Self::send", true),
                ("send", CallForm::OwnMethod, "Client::send", true),
                ("send", CallForm::OwnMethod, "other::Client::send", true),
                ("send", CallForm::OwnMethod, "Inner::send", false),
                ("send", CallForm::OwnMethod, "send", false),
                ("Self::send", CallForm::Path, "Client::send", true),
                ("Self::send", CallForm::Path, "send", false),
                ("Storage::load", CallForm::Path, "Storage::load", true),
                (
                    "Storage::load",
                    CallForm::Path,
                    "crate::storage::Storage::load",
                    true,
                ),
                (
                    "Storage::load",
                    CallForm::Path,
                    "storage::Storage::load",
                    true,
                ),
                ("Storage::load", CallForm::Path, "Cache::load", false),
                ("Storage::load", CallForm::Path, "load", false),
                ("load", CallForm::Path, "load", true),
                ("load", CallForm::Path, "crate::store::load", true),
                ("load", CallForm::Path, "Cache::load", false),
                ("load", CallForm::Path, "Self::load", false),
                ("Cache::load", CallForm::Path, "cache::Cache::load", true),
                ("Cache::load", CallForm::Path, "Store::load", false),
                ("Cache::load", CallForm::Path, "load", false),
                ("Client::load", CallForm::Path, "Self::load", true),
                ("load_all", CallForm::Path, "storage::load_all", true),
                (
                    "Codec::decode",
                    CallForm::Generic,
                    "codec::Codec::decode",
                    true,
                ),
                ("Codec::decode", CallForm::Generic, "decode", false),
                ("new", CallForm::Generic, "Storage::new", true),
                ("callback", CallForm::Local, "callback", true),
            ] {
                assert_eq!(
                    documents(resolver, call, form, bullet),
                    expected,
                    "`{call}` ({form:?}) and `{bullet}`"
                );
            }
        });
    }

    #[test]
    fn the_second_pass_links_only_different_qualifiers_of_path_calls() {
        let links = QualifierLinks::new(["YamlConfig".to_owned(), "Loader".to_owned()], []);
        let linked = |call: &str, form: CallForm, bullet: &str| {
            let callee = callee(call, form);
            let fact = ResolvedCallee {
                target: Target::Unresolved(callee.path.clone()),
                callee: &callee,
            };
            let path = SymbolPath::parse(bullet).expect("valid path");
            let documented = ResolvedPath {
                target: Target::Unresolved(path.clone()),
                path: &path,
            };
            PathResolver::matches_linked(&fact, &documented, &links)
        };
        assert!(linked(
            "ServerConfig::from_yaml_file",
            CallForm::Path,
            "YamlConfig::from_yaml_file"
        ));
        assert!(linked("T::Loader::load", CallForm::Generic, "Cache::load"));
        assert!(!linked(
            "a::Loader::load",
            CallForm::Path,
            "b::Loader::load"
        ));
        assert!(!linked("Storage::load", CallForm::Path, "Cache::load"));
        assert!(!linked("load", CallForm::Path, "Loader::load"));
        assert!(!linked("load", CallForm::Method, "Loader::load"));
        assert!(!linked("Loader::load", CallForm::Local, "Cache::load"));
    }

    #[test]
    fn bullets_name_the_same_callee_by_their_resolved_paths() {
        let source_text = concat!(
            "use crate::storage::Storage;\n",
            "use store::load;\n",
            "mod cache;\n",
            "impl Client {\n",
            "    fn subject(&self) -> Result<(), E> { Ok(()) }\n",
            "}\n",
        );
        with_resolver(source_text, |resolver| {
            let same = |left: &str, right: &str| {
                let left = WrittenPath::parse(left).expect("valid path");
                let right = WrittenPath::parse(right).expect("valid path");
                ResolvedPath {
                    path: &left.path,
                    target: resolver.resolve(&left.path, left.is_rooted),
                }
                .names_same_callee(&ResolvedPath {
                    path: &right.path,
                    target: resolver.resolve(&right.path, right.is_rooted),
                })
            };
            for (left, right, expected) in [
                ("Self::send", "Client::send", true),
                ("Self::send", "Self::load", false),
                ("load", "store::load", true),
                ("load", "load", true),
                ("Storage::load", "crate::storage::Storage::load", true),
                ("cache::load", "crate::cache::load", true),
                ("Store::insert", "Cache::insert", false),
                ("load", "other::load", false),
                ("Self::load", "load", false),
            ] {
                assert_eq!(same(left, right), expected, "`{left}` and `{right}`");
                assert_eq!(same(right, left), expected, "`{right}` and `{left}`");
            }
        });
    }
}
