//! A per-file index of fn bodies by name, of the fns of inherent impls by self type, of every
//! identifier in the file, of the names under which two different qualifiers may name the same
//! symbol, of the types the file declares or imports, and of the `From` conversions between error
//! types.

use std::collections::HashMap;
use std::collections::HashSet;

use proc_macro2::TokenStream;
use proc_macro2::TokenTree;
use syn::visit::Visit;

use crate::rules::errors_doc::pass_through::OutcomeLeaf;
use crate::rules::errors_doc::pass_through::outcome_leaves;
use crate::rules::errors_doc::symbol::QualifierLinks;
use crate::rules::errors_doc::symbol::SymbolScope;
use crate::syntax::blocks;
use crate::syntax::symbol_path::SymbolPath;
use crate::syntax::symbol_path::is_upper_camel_case;
use crate::syntax::types::DeclaredReturn;
use crate::syntax::types::declared_return;
use crate::syntax::types::declared_type;
use crate::syntax::types::impl_future_output;
use crate::syntax::types::type_last_segment;

/// What the `errors-doc` checks need to know about the whole file a fn is in.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the file's syntax tree.
#[derive(Default)]
pub struct FileIndex<'ast> {
    /// Every fn with a body in the file (free fns, inherent and trait impl methods, trait default
    /// methods), keyed by the fn's name.
    helper_fns: HashMap<String, Vec<HelperFn<'ast>>>,

    /// How often each identifier appears in the file, including inside macro invocations, which
    /// tells the names that a `use` item imports but the file never names again.
    identifier_counts: HashMap<String, usize>,

    /// The traits the file declares or implements.
    trait_names: HashSet<String>,

    /// The names that `use` items import into the file.
    imported_names: HashSet<String>,

    /// The `(original, alias)` pairs of `use .. as ..` renames and `type .. = ..` aliases.
    aliases: Vec<(String, String)>,

    /// The `(original, alias)` pairs of `type .. = ..` aliases.
    type_aliases: Vec<(String, String)>,

    /// The names of every `type .. = ..` alias and the names that `use .. as ..` renames import.
    alias_names: HashSet<String>,

    /// The paths that `use` items import, keyed by the name they import them under.
    imported_paths: HashMap<String, SymbolPath>,

    /// The names of the structs and enums the file declares.
    declared_types: HashSet<String>,

    /// The conversions of the file's `impl From<S> for T` items and `#[from]` variant fields.
    conversions: Vec<Conversion>,

    /// The names of the fns of the file's inherent impls, by the last segment of the impl's self
    /// type.
    inherent_fns: HashMap<String, HashSet<String>>,

    /// The names of the inline modules around each module of the file, outermost first, by the
    /// module's index. The file's root module has index 0.
    module_paths: Vec<Vec<String>>,

    /// The indices into [`Self::module_paths`] of the inline modules around the item the walk is
    /// in, innermost last.
    module_stack: Vec<usize>,

    /// The impl self types and traits around the item the walk is in.
    owner_stack: Vec<Owner<'ast>>,

    /// The names that each module's `use` items and declared items bind, outside fn bodies, by the
    /// names of the inline modules around the module, outermost first.
    scopes: HashMap<Vec<String>, ModuleScope>,

    /// How many fn bodies the walk is in.
    fn_depth: usize,
}

impl<'ast> FileIndex<'ast> {
    /// # Returns
    ///
    /// The index of `syntax_tree`.
    pub fn build(syntax_tree: &'ast syn::File) -> Self {
        let mut file_index = Self {
            module_paths: vec![Vec::new()],
            ..Self::default()
        };
        file_index.visit_file(syntax_tree);
        file_index
    }

    /// # Returns
    ///
    /// The fns named `name` anywhere in the file.
    pub fn helper_fns(&self, name: &str) -> &[HelperFn<'ast>] {
        self.helper_fns.get(name).map_or(&[], Vec::as_slice)
    }

    /// # Returns
    ///
    /// The names that the `use` items and the declared items of the inline module at `module_path`
    /// bind outside fn bodies, if it has any. Inline modules of the same name at the same path
    /// share one scope.
    pub fn module_scope(&self, module_path: &[String]) -> Option<&ModuleScope> {
        self.scopes.get(module_path)
    }

    /// Finds the free fns named `name` that an unqualified call in the inline module at
    /// `module_path` may call: those declared in that module or in a module around it, from the
    /// innermost such module that declares one.
    ///
    /// # Returns
    ///
    /// The fns.
    pub fn free_fns_in_scope(&self, name: &str, module_path: &[String]) -> Vec<HelperFn<'ast>> {
        let in_scope: Vec<(usize, HelperFn<'ast>)> = self
            .helper_fns(name)
            .iter()
            .filter(|helper_fn| helper_fn.kind == HelperKind::Free)
            .filter_map(|helper_fn| {
                let fn_module_path = self
                    .module_paths
                    .get(helper_fn.module_index)
                    .map_or(&[][..], Vec::as_slice);
                module_path
                    .starts_with(fn_module_path)
                    .then_some((fn_module_path.len(), *helper_fn))
            })
            .collect();
        let Some(innermost) = in_scope.iter().map(|(depth, _)| *depth).max() else {
            return Vec::new();
        };
        in_scope
            .into_iter()
            .filter(|(depth, _)| *depth == innermost)
            .map(|(_, helper_fn)| helper_fn)
            .collect()
    }

    /// # Returns
    ///
    /// Whether `name` is the name of a `type .. = ..` alias of the file, or a name that a
    /// `use .. as ..` rename imports.
    pub fn is_alias_name(&self, name: &str) -> bool {
        self.alias_names.contains(name)
    }

    /// Classifies the declared return type of `helper_fn`, as [`declared_return`] does, or the
    /// `Output` of an `impl Future<Output = ..>` return type of a fn that isn't `async` if
    /// `is_future` is set, since the call's value is then a future that the caller runs. Any other
    /// return type of such a fn is unknown. The type parameters of the fn and of the impl or trait
    /// it is declared in, the file's aliases, as [`Self::is_alias_name`] decides, and `Self` in a
    /// trait or in an impl whose self type's name ends with `Result` may hide a `Result`.
    ///
    /// # Returns
    ///
    /// What the return type tells.
    pub fn declared_return(&self, helper_fn: &HelperFn<'_>, is_future: bool) -> DeclaredReturn {
        let is_self_opaque = helper_fn.kind == HelperKind::Trait
            || helper_fn
                .owner
                .is_none_or(|owner| owner.to_string().ends_with("Result"));
        let generics = std::iter::once(&helper_fn.sig.generics).chain(helper_fn.owner_generics);
        let type_params: HashSet<String> = generics
            .flat_map(syn::Generics::type_params)
            .map(|type_param| type_param.ident.to_string())
            .collect();
        let is_opaque_name = |ident: &syn::Ident| {
            let name = ident.to_string();
            (is_self_opaque && name == "Self")
                || type_params.contains(&name)
                || self.is_alias_name(&name)
        };
        let sig = helper_fn.sig;
        if !is_future || sig.asyncness.is_some() {
            return declared_return(&sig.output, &is_opaque_name);
        }
        match &sig.output {
            syn::ReturnType::Type(_, ty) => impl_future_output(ty)
                .map_or(DeclaredReturn::Unknown, |output| {
                    declared_type(output, &is_opaque_name)
                }),
            syn::ReturnType::Default => DeclaredReturn::Unknown,
        }
    }

    /// # Returns
    ///
    /// Whether an inherent impl of the file whose self type's last segment is `type_name` has a fn
    /// named `fn_name`.
    pub fn has_inherent_fn(&self, type_name: &str, fn_name: &str) -> bool {
        self.inherent_fns
            .get(type_name)
            .is_some_and(|fn_names| fn_names.contains(fn_name))
    }

    /// Builds the qualifier links of the file:
    ///
    /// * The traits the file declares or implements are trait names.
    /// * So is a name that a `use` item imports but that the file never names again, since a trait
    ///   imported only for its methods looks like that.
    /// * Every `use .. as ..` rename and `type .. = ..` alias links its two names.
    ///
    /// # Returns
    ///
    /// The file's qualifier links.
    pub fn qualifier_links(&self) -> QualifierLinks {
        let imported_only = self
            .imported_names
            .iter()
            .filter(|name| self.identifier_counts.get(*name).copied() == Some(1));
        QualifierLinks::new(
            self.trait_names.iter().chain(imported_only).cloned(),
            self.aliases.iter().cloned(),
        )
    }

    /// Builds the qualifier links of the file for calls, as [`Self::qualifier_links`] does, without
    /// the `use .. as ..` renames, which the resolution of a call's path follows already.
    ///
    /// # Returns
    ///
    /// The file's qualifier links for calls.
    pub fn call_qualifier_links(&self) -> QualifierLinks {
        let imported_only = self
            .imported_names
            .iter()
            .filter(|name| self.identifier_counts.get(*name).copied() == Some(1));
        QualifierLinks::new(
            self.trait_names.iter().chain(imported_only).cloned(),
            self.type_aliases.iter().cloned(),
        )
    }

    /// Finds the variants that a `From` conversion of an error of `source_type` into the type named
    /// `target` produces, through the file's conversions whose source matches `source_type`
    /// exactly.
    ///
    /// # Returns
    ///
    /// The variants, such as `DecodeError::Invalid`, or [`None`] if no conversion matches or one
    /// that matches has variants the index can't name.
    pub fn convert(&self, source_type: &SymbolPath, target: &str) -> Option<Vec<SymbolPath>> {
        let mut variants: Vec<SymbolPath> = Vec::new();
        for conversion in &self.conversions {
            if conversion.target != target || !conversion.source.matches_type(source_type) {
                continue;
            }
            for variant in conversion.variants.as_ref()? {
                if !variants.contains(variant) {
                    variants.push(variant.clone());
                }
            }
        }
        (!variants.is_empty()).then_some(variants)
    }

    /// Two type paths name the same type when their last segments are equal and, after a
    /// one-segment path that names no type the file declares is resolved through the file's `use`
    /// items, both are unqualified or both are qualified with the same qualifier. Two names of
    /// `Self` in `scope` also name the same type. So a declared `Error` never names `anyhow::Error`
    /// or `db::Error`, while `Error` imported from `anyhow` names `anyhow::Error`.
    ///
    /// # Returns
    ///
    /// Whether `left` and `right` name the same type.
    pub fn names_same_type(
        &self,
        scope: &SymbolScope,
        left: &SymbolPath,
        right: &SymbolPath,
    ) -> bool {
        let is_self_name = |path: &SymbolPath| path.len() == 1 && scope.is_self_name(path.last());
        if is_self_name(left) && is_self_name(right) {
            return true;
        }
        let (left, right) = (self.resolve_type(left), self.resolve_type(right));
        left.last() == right.last() && left.qualifier() == right.qualifier()
    }

    /// Records the conversion of an `impl From<S> for T` item, unless `S` is a type parameter of
    /// the impl. Its variants are those that the tail and `return` expressions of its `from` fn
    /// build.
    fn add_from_impl(&mut self, item_impl: &syn::ItemImpl) {
        let Some((trait_path, _)) = &item_impl.trait_ else {
            return;
        };
        let Some(trait_segment) = trait_path.segments.last() else {
            return;
        };
        if trait_segment.ident != "From" {
            return;
        }
        let syn::PathArguments::AngleBracketed(arguments) = &trait_segment.arguments else {
            return;
        };
        let Some(syn::GenericArgument::Type(syn::Type::Path(source_type))) = arguments.args.first()
        else {
            return;
        };
        let is_type_param = item_impl
            .generics
            .type_params()
            .any(|type_param| source_type.path.is_ident(&type_param.ident));
        let (Some(source), Some(target)) = (
            SymbolPath::from_syn_path(&source_type.path),
            type_last_segment(&item_impl.self_ty),
        ) else {
            return;
        };
        if is_type_param {
            return;
        }
        let from_block = item_impl
            .items
            .iter()
            .find_map(|impl_item| match impl_item {
                syn::ImplItem::Fn(impl_item_fn) if impl_item_fn.sig.ident == "from" => {
                    Some(&impl_item_fn.block)
                }
                _ => None,
            });
        let variants = from_block.and_then(|block| built_variants(block, &target));
        self.conversions.push(Conversion {
            source,
            target,
            variants,
        });
    }

    /// # Type Parameters
    ///
    /// * `'path` - The lifetime of the index and of `path`, which the returned path borrows from.
    ///
    /// # Returns
    ///
    /// The path that a `use` item of the file imports under the name of the one-segment `path`,
    /// unless the file declares a type of that name, or `path` itself otherwise.
    fn resolve_type<'path>(&'path self, path: &'path SymbolPath) -> &'path SymbolPath {
        if path.len() != 1 || self.declared_types.contains(path.last()) {
            return path;
        }
        self.imported_paths.get(path.last()).unwrap_or(path)
    }

    /// Records the paths that `tree`, under the path segments `prefix`, imports, by the name it
    /// imports them under. A glob or a `self` import names no type and isn't recorded.
    fn add_imported_paths(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>) {
        let (name, imported) = match tree {
            syn::UseTree::Path(use_path) => {
                prefix.push(use_path.ident.to_string());
                self.add_imported_paths(&use_path.tree, prefix);
                prefix.pop();
                return;
            }
            syn::UseTree::Group(use_group) => {
                for item in &use_group.items {
                    self.add_imported_paths(item, prefix);
                }
                return;
            }
            syn::UseTree::Glob(_) => return,
            syn::UseTree::Name(use_name) => (&use_name.ident, &use_name.ident),
            syn::UseTree::Rename(use_rename) => (&use_rename.rename, &use_rename.ident),
        };
        if imported == "self" {
            return;
        }
        let segments: Vec<String> = prefix
            .iter()
            .cloned()
            .chain(std::iter::once(imported.to_string()))
            .collect();
        if let Some(path) = SymbolPath::parse(&segments.join("::")) {
            self.imported_paths.insert(name.to_string(), path);
        }
    }

    /// Records the fns of `item_impl` if it is an inherent impl whose self type is a path.
    fn add_inherent_fns(&mut self, item_impl: &syn::ItemImpl) {
        if item_impl.trait_.is_some() {
            return;
        }
        let Some(type_name) = type_last_segment(&item_impl.self_ty) else {
            return;
        };
        let fn_names = self.inherent_fns.entry(type_name).or_default();
        for impl_item in &item_impl.items {
            if let syn::ImplItem::Fn(impl_item_fn) = impl_item {
                fn_names.insert(impl_item_fn.sig.ident.to_string());
            }
        }
    }

    /// Records the enum's name, and a conversion for every variant with a `#[from]` field.
    fn add_enum(&mut self, item_enum: &syn::ItemEnum) {
        let target = item_enum.ident.to_string();
        self.declared_types.insert(target.clone());
        for variant in &item_enum.variants {
            let from_field = variant
                .fields
                .iter()
                .find(|field| field.attrs.iter().any(|attr| attr.path().is_ident("from")));
            let Some(field) = from_field else {
                continue;
            };
            let syn::Type::Path(field_type) = &field.ty else {
                continue;
            };
            let (Some(source), Some(variant_path)) = (
                SymbolPath::from_syn_path(&field_type.path),
                SymbolPath::parse(&format!("{target}::{}", variant.ident)),
            ) else {
                continue;
            };
            self.conversions.push(Conversion {
                source,
                target: target.clone(),
                variants: Some(vec![variant_path]),
            });
        }
    }

    /// Records a fn body under its name, owned by the innermost impl or trait, in the innermost
    /// inline module.
    fn add_helper_fn(&mut self, sig: &'ast syn::Signature, block: &'ast syn::Block) {
        let owner = self.owner_stack.last().copied().unwrap_or(Owner::FREE);
        let module_index = self.module_stack.last().copied().unwrap_or_default();
        self.helper_fns
            .entry(sig.ident.to_string())
            .or_default()
            .push(HelperFn {
                owner: owner.ident,
                kind: owner.kind,
                sig,
                block,
                owner_generics: owner.generics,
                module_index,
            });
    }

    /// Counts every identifier of `tokens`, including the ones in nested groups.
    fn add_token_identifiers(&mut self, tokens: &TokenStream) {
        for token_tree in tokens.clone() {
            match token_tree {
                TokenTree::Ident(ident) => self.add_identifier(&ident),
                TokenTree::Group(group) => self.add_token_identifiers(&group.stream()),
                TokenTree::Punct(_) | TokenTree::Literal(_) => {}
            }
        }
    }

    /// Counts one occurrence of `ident`.
    fn add_identifier(&mut self, ident: &proc_macro2::Ident) {
        *self.identifier_counts.entry(ident.to_string()).or_default() += 1;
    }

    /// Runs `visit` with `owner` as the innermost owner of the fns it finds.
    fn with_owner(&mut self, owner: Owner<'ast>, visit: impl FnOnce(&mut Self)) {
        self.owner_stack.push(owner);
        visit(self);
        self.owner_stack.pop();
    }

    /// Runs `visit` inside a fn body, as [`Self::fn_depth`] counts it, with no owner.
    fn in_fn_body(&mut self, visit: impl FnOnce(&mut Self)) {
        self.fn_depth += 1;
        self.with_owner(Owner::FREE, visit);
        self.fn_depth -= 1;
    }
}

impl<'ast> Visit<'ast> for FileIndex<'ast> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if self.fn_depth == 0 {
            let module_index = self.module_stack.last().copied().unwrap_or_default();
            let module_path = self
                .module_paths
                .get(module_index)
                .cloned()
                .unwrap_or_default();
            self.scopes.entry(module_path).or_default().add_item(item);
        }
        syn::visit::visit_item(self, item);
    }

    fn visit_item_mod(&mut self, item_mod: &'ast syn::ItemMod) {
        let enclosing = self.module_stack.last().copied().unwrap_or_default();
        let mut module_path = self
            .module_paths
            .get(enclosing)
            .cloned()
            .unwrap_or_default();
        module_path.push(item_mod.ident.to_string());
        self.module_stack.push(self.module_paths.len());
        self.module_paths.push(module_path);
        syn::visit::visit_item_mod(self, item_mod);
        self.module_stack.pop();
    }

    fn visit_item_impl(&mut self, item_impl: &'ast syn::ItemImpl) {
        self.add_from_impl(item_impl);
        self.add_inherent_fns(item_impl);
        if let Some((trait_path, _)) = &item_impl.trait_
            && let Some(trait_segment) = trait_path.segments.last()
        {
            self.trait_names.insert(trait_segment.ident.to_string());
        }
        let ident = match &*item_impl.self_ty {
            syn::Type::Path(type_path) => {
                type_path.path.segments.last().map(|segment| &segment.ident)
            }
            _ => None,
        };
        let kind = if item_impl.trait_.is_some() {
            HelperKind::TraitImpl
        } else {
            HelperKind::Inherent
        };
        let owner = Owner {
            ident,
            kind,
            generics: Some(&item_impl.generics),
        };
        self.with_owner(owner, |file_index| {
            syn::visit::visit_item_impl(file_index, item_impl);
        });
    }

    fn visit_item_trait(&mut self, item_trait: &'ast syn::ItemTrait) {
        self.trait_names.insert(item_trait.ident.to_string());
        let owner = Owner {
            ident: Some(&item_trait.ident),
            kind: HelperKind::Trait,
            generics: Some(&item_trait.generics),
        };
        self.with_owner(owner, |file_index| {
            syn::visit::visit_item_trait(file_index, item_trait);
        });
    }

    fn visit_item_fn(&mut self, item_fn: &'ast syn::ItemFn) {
        self.add_helper_fn(&item_fn.sig, &item_fn.block);
        self.in_fn_body(|file_index| {
            syn::visit::visit_item_fn(file_index, item_fn);
        });
    }

    fn visit_impl_item_fn(&mut self, impl_item_fn: &'ast syn::ImplItemFn) {
        self.add_helper_fn(&impl_item_fn.sig, &impl_item_fn.block);
        self.in_fn_body(|file_index| {
            syn::visit::visit_impl_item_fn(file_index, impl_item_fn);
        });
    }

    fn visit_trait_item_fn(&mut self, trait_item_fn: &'ast syn::TraitItemFn) {
        if let Some(block) = &trait_item_fn.default {
            self.add_helper_fn(&trait_item_fn.sig, block);
        }
        self.in_fn_body(|file_index| {
            syn::visit::visit_trait_item_fn(file_index, trait_item_fn);
        });
    }

    fn visit_item_enum(&mut self, item_enum: &'ast syn::ItemEnum) {
        self.add_enum(item_enum);
        syn::visit::visit_item_enum(self, item_enum);
    }

    fn visit_item_struct(&mut self, item_struct: &'ast syn::ItemStruct) {
        self.declared_types.insert(item_struct.ident.to_string());
        syn::visit::visit_item_struct(self, item_struct);
    }

    fn visit_item_use(&mut self, item_use: &'ast syn::ItemUse) {
        self.add_imported_paths(&item_use.tree, &mut Vec::new());
        syn::visit::visit_item_use(self, item_use);
    }

    fn visit_item_type(&mut self, item_type: &'ast syn::ItemType) {
        self.alias_names.insert(item_type.ident.to_string());
        if let syn::Type::Path(type_path) = &*item_type.ty
            && let Some(original) = type_path.path.segments.last()
        {
            let alias = (original.ident.to_string(), item_type.ident.to_string());
            self.aliases.push(alias.clone());
            self.type_aliases.push(alias);
        }
        syn::visit::visit_item_type(self, item_type);
    }

    fn visit_use_name(&mut self, use_name: &'ast syn::UseName) {
        self.imported_names.insert(use_name.ident.to_string());
        syn::visit::visit_use_name(self, use_name);
    }

    fn visit_use_rename(&mut self, use_rename: &'ast syn::UseRename) {
        self.aliases
            .push((use_rename.ident.to_string(), use_rename.rename.to_string()));
        self.alias_names.insert(use_rename.rename.to_string());
        syn::visit::visit_use_rename(self, use_rename);
    }

    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        self.add_identifier(ident);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.add_token_identifiers(&mac.tokens);
        syn::visit::visit_macro(self, mac);
    }
}

/// A fn body of the file, with its signature and the type or trait it belongs to.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the file's syntax tree.
#[derive(Clone, Copy)]
pub struct HelperFn<'ast> {
    /// The last segment of the impl's self type, or the trait's name, or [`None`] for a free fn.
    pub owner: Option<&'ast syn::Ident>,

    /// The kind of item the fn is declared in.
    pub kind: HelperKind,

    pub sig: &'ast syn::Signature,
    pub block: &'ast syn::Block,

    /// The generics of the impl or trait the fn is declared in, or [`None`] for a free fn.
    owner_generics: Option<&'ast syn::Generics>,

    /// The index of the inline module the fn is declared in, as [`FileIndex::free_fns_in_scope`]
    /// reads it.
    module_index: usize,
}

impl<'ast> HelperFn<'ast> {
    /// # Returns
    ///
    /// The values that the fn may return, as [`outcome_leaves`] finds them in its tail and its
    /// `return` expressions, in that order.
    pub fn outcome_leaves(&self) -> Vec<OutcomeLeaf<'ast>> {
        let mut exit_collector = ExitCollector::default();
        exit_collector.visit_block(self.block);
        exit_leaves(blocks::tail(self.block), exit_collector.returned)
    }
}

/// The kinds of items a fn of the file is declared in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperKind {
    /// No impl or trait, such as a free fn, also in an inline module or inside another fn.
    Free,

    /// A fn of an inherent impl.
    Inherent,

    /// A fn of a trait impl.
    TraitImpl,

    /// A trait's default method.
    Trait,
}

/// The names that the `use` items and the declared items of one module, or of one fn body, bind.
#[derive(Debug, Default)]
pub struct ModuleScope {
    bindings: HashMap<String, Binding>,

    /// Whether a `use super::*;` item makes the names of the enclosing module visible.
    inherits_parent: bool,
}

impl ModuleScope {
    /// # Returns
    ///
    /// The binding of `name`, if the scope binds it.
    pub fn binding(&self, name: &str) -> Option<&Binding> {
        self.bindings.get(name)
    }

    /// # Returns
    ///
    /// Whether a `use super::*;` item makes the names of the enclosing module visible.
    pub const fn inherits_parent(&self) -> bool {
        self.inherits_parent
    }

    /// Records the names that `item` binds:
    ///
    /// * A `use` item binds the names it imports, as [`Self::add_use_tree`] records them.
    /// * A fn, struct, enum, union, trait, type alias, const, static or module is declared under
    ///   its name.
    /// * Any other item binds nothing.
    pub fn add_item(&mut self, item: &syn::Item) {
        let declared = match item {
            syn::Item::Use(item_use) => {
                self.add_use_tree(
                    &item_use.tree,
                    &mut Vec::new(),
                    item_use.leading_colon.is_some(),
                );
                return;
            }
            syn::Item::Fn(item_fn) => &item_fn.sig.ident,
            syn::Item::Struct(item_struct) => &item_struct.ident,
            syn::Item::Enum(item_enum) => &item_enum.ident,
            syn::Item::Union(item_union) => &item_union.ident,
            syn::Item::Trait(item_trait) => &item_trait.ident,
            syn::Item::Type(item_type) => &item_type.ident,
            syn::Item::Const(item_const) => &item_const.ident,
            syn::Item::Static(item_static) => &item_static.ident,
            syn::Item::Mod(item_mod) => &item_mod.ident,
            _ => return,
        };
        self.bind(declared.to_string(), Binding::Declared);
    }

    /// Records the names that `tree`, under the path segments `prefix`, imports:
    ///
    /// * `use a::b::c;` binds `c` to `a::b::c`, and `use a::b::{self, d as e};` binds `b` to `a::b`
    ///   and `e` to `a::b::d`.
    /// * `use super::*;` makes the names of the enclosing module visible. Any other glob, and a
    ///   rename to `_`, binds nothing.
    /// * The import is rooted if the tree starts with `::` (`has_leading_colon` is set), or with
    ///   `crate`, and relative to the module if it starts with `self` or `super`.
    fn add_use_tree(
        &mut self,
        tree: &syn::UseTree,
        prefix: &mut Vec<String>,
        has_leading_colon: bool,
    ) {
        let (name, imported) = match tree {
            syn::UseTree::Path(use_path) => {
                prefix.push(use_path.ident.to_string());
                self.add_use_tree(&use_path.tree, prefix, has_leading_colon);
                prefix.pop();
                return;
            }
            syn::UseTree::Group(use_group) => {
                for item in &use_group.items {
                    self.add_use_tree(item, prefix, has_leading_colon);
                }
                return;
            }
            syn::UseTree::Glob(_) => {
                if prefix.as_slice() == ["super"] {
                    self.inherits_parent = true;
                }
                return;
            }
            syn::UseTree::Name(use_name) => (&use_name.ident, &use_name.ident),
            syn::UseTree::Rename(use_rename) => (&use_rename.rename, &use_rename.ident),
        };
        let mut segments = prefix.clone();
        let name = if imported == "self" {
            let Some(last) = prefix.last() else {
                return;
            };
            if name == "self" {
                last.clone()
            } else {
                name.to_string()
            }
        } else {
            segments.push(imported.to_string());
            name.to_string()
        };
        if name == "_" {
            return;
        }
        let first = segments.first().map(String::as_str);
        let anchor = if has_leading_colon || first == Some("crate") {
            PathAnchor::Rooted
        } else if matches!(first, Some("self" | "super")) {
            PathAnchor::Relative
        } else {
            PathAnchor::Unanchored
        };
        if let Some(path) = SymbolPath::parse(&segments.join("::")) {
            self.bind(name, Binding::Import { path, anchor });
        }
    }

    /// Binds `name` to `binding`. A name bound to two different bindings is ambiguous.
    fn bind(&mut self, name: String, binding: Binding) {
        match self.bindings.get_mut(&name) {
            Some(existing) if *existing != binding => *existing = Binding::Ambiguous,
            Some(_) => {}
            None => {
                self.bindings.insert(name, binding);
            }
        }
    }
}

/// What a name of a [`ModuleScope`] is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// A `use` item imports `path` under the name.
    Import {
        path: SymbolPath,

        /// Where the `use` item starts: [`PathAnchor::Rooted`] with `::` or `crate`, and
        /// [`PathAnchor::Relative`] with `self` or `super`.
        anchor: PathAnchor,
    },

    /// The module declares an item of the name.
    Declared,

    /// The name is bound twice, differently, so it is left unresolved.
    Ambiguous,
}

/// Where a path starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAnchor {
    /// The path starts at the crate's root or above the module.
    Rooted,

    /// The path starts at the module, whose own path the linter doesn't know.
    Relative,

    /// The path starts at what its first segment names, such as an external crate.
    Unanchored,
}

/// Collects the expressions through which an error may leave a fn body or a closure: the values of
/// its `return` expressions and the operands of its `?` expressions, outside nested closures, async
/// blocks and items.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree being walked.
#[derive(Default)]
pub struct ExitCollector<'ast> {
    pub returned: Vec<&'ast syn::Expr>,
    pub tried: Vec<&'ast syn::Expr>,
}

impl<'ast> Visit<'ast> for ExitCollector<'ast> {
    fn visit_expr_closure(&mut self, _closure: &'ast syn::ExprClosure) {}

    fn visit_expr_async(&mut self, _expr_async: &'ast syn::ExprAsync) {}

    fn visit_item(&mut self, _item: &'ast syn::Item) {}

    fn visit_expr_return(&mut self, expr_return: &'ast syn::ExprReturn) {
        if let Some(returned) = &expr_return.expr {
            self.returned.push(returned);
        }
        syn::visit::visit_expr_return(self, expr_return);
    }

    fn visit_expr_try(&mut self, expr_try: &'ast syn::ExprTry) {
        self.tried.push(&expr_try.expr);
        syn::visit::visit_expr_try(self, expr_try);
    }
}

/// # Returns
///
/// The values that `closure` may return, as [`outcome_leaves`] finds them in its body and its
/// `return` expressions, in that order.
pub fn closure_outcome_leaves(closure: &syn::ExprClosure) -> Vec<OutcomeLeaf<'_>> {
    let mut exit_collector = ExitCollector::default();
    exit_collector.visit_expr(&closure.body);
    exit_leaves(Some(&closure.body), exit_collector.returned)
}

/// A `From` conversion between two error types.
#[derive(Debug, Clone)]
struct Conversion {
    source: SymbolPath,

    /// The last segment of the target type.
    target: String,

    /// The variants of the target that the conversion builds, or [`None`] if the index can't name
    /// them all.
    variants: Option<Vec<SymbolPath>>,
}

/// An impl or a trait that the fns found inside it belong to, or none of them.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the file's syntax tree.
#[derive(Clone, Copy)]
struct Owner<'ast> {
    /// The last segment of the impl's self type, or the trait's name.
    ident: Option<&'ast syn::Ident>,

    kind: HelperKind,

    /// The generics of the impl or the trait.
    generics: Option<&'ast syn::Generics>,
}

impl Owner<'_> {
    /// The owner of the fns that no impl or trait holds.
    const FREE: Self = Self {
        ident: None,
        kind: HelperKind::Free,
        generics: None,
    };
}

/// Collects the variants that a `from` fn of an impl for `target` builds in its tail and `return`
/// expressions, looking through blocks, `if` and `match`. `Self::V` is spelled `target::V`.
///
/// # Returns
///
/// The variants, or [`None`] if some returned expression isn't a variant of `target`.
fn built_variants(block: &syn::Block, target: &str) -> Option<Vec<SymbolPath>> {
    let mut exit_collector = ExitCollector::default();
    exit_collector.visit_block(block);
    let mut variants = Vec::new();
    if let Some(tail) = blocks::tail(block) {
        collect_built_variants(tail, target, &mut variants)?;
    }
    for returned in exit_collector.returned {
        collect_built_variants(returned, target, &mut variants)?;
    }
    (!variants.is_empty()).then_some(variants)
}

/// Adds the variants of `target` that `expr` builds to `variants`.
///
/// # Returns
///
/// [`None`] if some branch of `expr` isn't a variant of `target`.
fn collect_built_variants(
    expr: &syn::Expr,
    target: &str,
    variants: &mut Vec<SymbolPath>,
) -> Option<()> {
    let path = match expr {
        syn::Expr::Paren(expr_paren) => {
            return collect_built_variants(&expr_paren.expr, target, variants);
        }
        syn::Expr::Block(expr_block) => {
            return collect_block_variants(&expr_block.block, target, variants);
        }
        syn::Expr::If(expr_if) => {
            collect_block_variants(&expr_if.then_branch, target, variants)?;
            let (_, else_branch) = expr_if.else_branch.as_ref()?;
            return collect_built_variants(else_branch, target, variants);
        }
        syn::Expr::Match(expr_match) => {
            for arm in &expr_match.arms {
                collect_built_variants(&arm.body, target, variants)?;
            }
            return Some(());
        }
        syn::Expr::Call(call) => match &*call.func {
            syn::Expr::Path(expr_path) => &expr_path.path,
            _ => return None,
        },
        syn::Expr::Path(expr_path) => &expr_path.path,
        syn::Expr::Struct(expr_struct) => &expr_struct.path,
        _ => return None,
    };
    let mut segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    let [.., qualifier, last] = segments.as_mut_slice() else {
        return None;
    };
    if qualifier == "Self" {
        target.clone_into(qualifier);
    }
    if qualifier != target || !is_upper_camel_case(last) {
        return None;
    }
    let variant = SymbolPath::parse(&format!("{qualifier}::{last}"))?;
    if !variants.contains(&variant) {
        variants.push(variant);
    }
    Some(())
}

/// Adds the variants of `target` that the tail expression of `block` builds to `variants`.
///
/// # Returns
///
/// [`None`] if `block` has no tail expression or some branch of it isn't a variant of `target`.
fn collect_block_variants(
    block: &syn::Block,
    target: &str,
    variants: &mut Vec<SymbolPath>,
) -> Option<()> {
    collect_built_variants(blocks::tail(block)?, target, variants)
}

/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the expressions are in.
///
/// # Returns
///
/// The leaves of `tail`, if there is one, then of each of `returned`, as [`outcome_leaves`] finds
/// them.
fn exit_leaves<'ast>(
    tail: Option<&'ast syn::Expr>,
    returned: Vec<&'ast syn::Expr>,
) -> Vec<OutcomeLeaf<'ast>> {
    tail.into_iter()
        .chain(returned)
        .flat_map(outcome_leaves)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_fns_are_indexed_with_their_owners() {
        let syntax_tree = syn::parse_file(
            "fn free() {}\nimpl S { fn method(&self) { fn inner() {} } }\ntrait T { fn provided() \
             {} fn required(); }\nmod m { fn nested() {} }\nimpl T for S { fn implemented() {} }",
        )
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let owners = |name| -> Vec<Option<String>> {
            file_index
                .helper_fns(name)
                .iter()
                .map(|helper_fn| helper_fn.owner.map(ToString::to_string))
                .collect()
        };
        let kinds = |name| -> Vec<HelperKind> {
            file_index
                .helper_fns(name)
                .iter()
                .map(|helper_fn| helper_fn.kind)
                .collect()
        };
        assert_eq!(owners("free"), [None]);
        assert_eq!(owners("method"), [Some("S".to_owned())]);
        assert_eq!(owners("provided"), [Some("T".to_owned())]);
        assert_eq!(owners("nested"), [None]);
        assert_eq!(owners("required"), []);
        assert_eq!(owners("implemented"), [Some("S".to_owned())]);
        assert_eq!(kinds("free"), [HelperKind::Free]);
        assert_eq!(kinds("method"), [HelperKind::Inherent]);
        assert_eq!(kinds("provided"), [HelperKind::Trait]);
        assert_eq!(kinds("nested"), [HelperKind::Free]);
        assert_eq!(kinds("implemented"), [HelperKind::TraitImpl]);
        assert_eq!(kinds("inner"), [HelperKind::Free]);
    }

    #[test]
    fn free_fns_in_scope_follow_inline_modules() {
        let syntax_tree = syn::parse_file(concat!(
            "fn wrap() {}\n",
            "fn root_only() {}\n",
            "impl S { fn method() {} }\n",
            "mod inner {\n",
            "    fn wrap() {}\n",
            "    fn method() {}\n",
            "    mod deeper { fn deep() {} }\n",
            "}\n",
            "mod other { fn other_only() { fn local() {} } }\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let module_path = |path: &[&str]| -> Vec<String> {
            path.iter().map(|segment| (*segment).to_owned()).collect()
        };
        let in_scope = |name: &str, path: &[&str]| -> Vec<Vec<String>> {
            file_index
                .free_fns_in_scope(name, &module_path(path))
                .iter()
                .map(|helper_fn| file_index.module_paths[helper_fn.module_index].clone())
                .collect()
        };
        assert_eq!(in_scope("wrap", &[]), [module_path(&[])]);
        assert_eq!(in_scope("wrap", &["inner"]), [module_path(&["inner"])]);
        assert_eq!(
            in_scope("wrap", &["inner", "deeper"]),
            [module_path(&["inner"])]
        );
        assert_eq!(in_scope("wrap", &["other"]), [module_path(&[])]);
        assert_eq!(
            in_scope("root_only", &["inner", "deeper"]),
            [module_path(&[])]
        );
        assert_eq!(in_scope("method", &[]), Vec::<Vec<String>>::new());
        assert_eq!(in_scope("method", &["inner"]), [module_path(&["inner"])]);
        assert_eq!(in_scope("deep", &["inner"]), Vec::<Vec<String>>::new());
        assert_eq!(
            in_scope("deep", &["inner", "deeper"]),
            [module_path(&["inner", "deeper"])]
        );
        assert_eq!(
            in_scope("other_only", &["inner"]),
            Vec::<Vec<String>>::new()
        );
        assert_eq!(in_scope("local", &["other"]), [module_path(&["other"])]);
        assert_eq!(in_scope("missing", &[]), Vec::<Vec<String>>::new());
    }

    #[test]
    fn identifiers_in_macro_tokens_count_as_uses_of_an_import() {
        let syntax_tree = syn::parse_file("use store::Store;\nfn f() { spawn!(Store::open()); }")
            .expect("valid file");
        let qualifier_links = FileIndex::build(&syntax_tree).qualifier_links();
        assert!(!qualifier_links.are_linked("Cache", "Store"));
    }

    #[test]
    fn qualifier_links_hold_traits_imported_only_names_and_aliases() {
        let syntax_tree = syn::parse_file(
            "use config::YamlConfig;\nuse store::Store;\nuse crate::Error as CacheError;\ntype \
             DbError = sqlx::Error;\ntrait Local {}\nimpl Display for S {}\nfn f() { \
             Store::open(); }",
        )
        .expect("valid file");
        let qualifier_links = FileIndex::build(&syntax_tree).qualifier_links();
        for (left, right) in [
            ("ServerConfig", "YamlConfig"),
            ("S", "Local"),
            ("S", "Display"),
            ("Error", "CacheError"),
            ("DbError", "Error"),
        ] {
            assert!(
                qualifier_links.are_linked(left, right),
                "`{left}` and `{right}`"
            );
        }
        assert!(!qualifier_links.are_linked("Cache", "Store"));
        assert!(!qualifier_links.are_linked("Cache", "Storage"));
    }

    #[test]
    fn call_qualifier_links_hold_traits_imported_only_names_and_type_aliases() {
        let syntax_tree = syn::parse_file(
            "use config::YamlConfig;\nuse crate::Error as CacheError;\ntype Db = \
             sqlx::Pool;\ntrait Local {}\nimpl Display for S {}\nfn f() -> Result<(), CacheError> \
             { Ok(()) }",
        )
        .expect("valid file");
        let call_qualifier_links = FileIndex::build(&syntax_tree).call_qualifier_links();
        for (left, right) in [
            ("ServerConfig", "YamlConfig"),
            ("S", "Local"),
            ("S", "Display"),
            ("Db", "Pool"),
        ] {
            assert!(
                call_qualifier_links.are_linked(left, right),
                "`{left}` and `{right}`"
            );
        }
        assert!(!call_qualifier_links.are_linked("Error", "CacheError"));
    }

    #[test]
    fn conversions_come_from_from_impls_and_from_fields() {
        let syntax_tree = syn::parse_file(concat!(
            "enum DecodeError { Incomplete, Invalid(ProtocolError) }\n",
            "impl From<ProtocolError> for DecodeError {\n",
            "    fn from(error: ProtocolError) -> Self { Self::Invalid(error) }\n",
            "}\n",
            "impl From<ReadError> for DecodeError {\n",
            "    fn from(error: ReadError) -> Self {\n",
            "        match error { ReadError::Eof => Self::Incomplete, _ => \
             DecodeError::Invalid(x) }\n",
            "    }\n",
            "}\n",
            "impl From<OpaqueError> for DecodeError {\n",
            "    fn from(error: OpaqueError) -> Self { convert(error) }\n",
            "}\n",
            "impl<E> From<E> for Wrapper { fn from(error: E) -> Self { Self::Any } }\n",
            "enum InternalError { Creation(#[from] std::io::Error), Other(String) }\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let path = |text: &str| SymbolPath::parse(text).expect("valid path");
        let converted = |source: &str, target: &str| {
            file_index
                .convert(&path(source), target)
                .map(|variants| variants.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        assert_eq!(
            converted("ProtocolError", "DecodeError"),
            Some(vec!["DecodeError::Invalid".to_owned()])
        );
        assert_eq!(
            converted("rmp::ReadError", "DecodeError"),
            Some(vec![
                "DecodeError::Incomplete".to_owned(),
                "DecodeError::Invalid".to_owned()
            ])
        );
        assert_eq!(converted("OpaqueError", "DecodeError"), None);
        assert_eq!(converted("Anything", "Wrapper"), None);
        assert_eq!(
            converted("io::Error", "InternalError"),
            Some(vec!["InternalError::Creation".to_owned()])
        );
        assert_eq!(converted("fmt::Error", "InternalError"), None);
    }

    #[test]
    fn same_type_needs_equal_qualifiers_after_imports_resolve() {
        let syntax_tree = syn::parse_file(concat!(
            "use std::io::Error as IoError;\n",
            "use anyhow::{Context, Error as AnyError};\n",
            "use crate::db::Store;\n",
            "enum Error { A }\n",
            "struct Config;\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let scope = SymbolScope::new(["Config".to_owned()], []);
        let path = |text: &str| SymbolPath::parse(text).expect("valid path");
        let same =
            |left: &str, right: &str| file_index.names_same_type(&scope, &path(left), &path(right));
        assert!(same("Error", "Error"));
        assert!(same("io::Error", "std::io::Error"));
        assert!(same("IoError", "io::Error"));
        assert!(same("AnyError", "anyhow::Error"));
        assert!(same("Store", "db::Store"));
        assert!(same("Self", "Config"));
        assert!(!same("Error", "anyhow::Error"));
        assert!(!same("db::Error", "Error"));
        assert!(!same("Unknown", "db::Unknown"));
        assert!(!same("fmt::Error", "io::Error"));
        assert!(!same("IoError", "Error"));
    }

    #[test]
    fn inherent_fns_are_indexed_by_their_self_type() {
        let syntax_tree = syn::parse_file(
            "impl<T> Client<T> { fn submit(&self) {} }\nimpl Submitter for Server { fn \
             submit(&self) {} }\nfn submit() {}",
        )
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        assert!(file_index.has_inherent_fn("Client", "submit"));
        assert!(!file_index.has_inherent_fn("Server", "submit"));
        assert!(!file_index.has_inherent_fn("Client", "cancel"));
    }

    #[test]
    fn declared_returns_read_the_fn_and_owner_generics_aliases_and_self() {
        let syntax_tree = syn::parse_file(concat!(
            "type Outcome = Result<u8, E>;\n",
            "use crate::Ctx as Alias;\n",
            "fn free() -> Ctx { Ctx }\n",
            "fn unit() {}\n",
            "fn generic<T>() -> T { T::default() }\n",
            "fn outcome() -> Outcome { Ok(1) }\n",
            "fn aliased() -> Alias { Alias }\n",
            "fn result() -> Result<u8, E> { Ok(1) }\n",
            "async fn awaited() -> Ctx { Ctx }\n",
            "fn future() -> impl Future<Output = Ctx> { async { Ctx } }\n",
            "fn boxed() -> BoxFuture<'static, Ctx> { todo() }\n",
            "impl<V> Cache<V> { fn get(&self) -> V { v() } fn new() -> Self { Self } }\n",
            "impl LoadResult { fn new() -> Self { Self } }\n",
            "impl Default for Ctx { fn default() -> Self { Self } }\n",
            "trait Tr { fn make() -> Self { todo() } }\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let declared = |name: &str, is_future: bool| -> Vec<DeclaredReturn> {
            file_index
                .helper_fns(name)
                .iter()
                .map(|helper_fn| file_index.declared_return(helper_fn, is_future))
                .collect()
        };
        assert_eq!(declared("free", false), [DeclaredReturn::NotResult]);
        assert_eq!(declared("unit", false), [DeclaredReturn::NotResult]);
        assert_eq!(declared("generic", false), [DeclaredReturn::Unknown]);
        assert_eq!(declared("outcome", false), [DeclaredReturn::Unknown]);
        assert_eq!(declared("aliased", false), [DeclaredReturn::Unknown]);
        assert_eq!(declared("result", false), [DeclaredReturn::Result]);
        assert_eq!(declared("get", false), [DeclaredReturn::Unknown]);
        assert_eq!(
            declared("new", false),
            [DeclaredReturn::NotResult, DeclaredReturn::Unknown]
        );
        assert_eq!(declared("default", false), [DeclaredReturn::NotResult]);
        assert_eq!(declared("make", false), [DeclaredReturn::Unknown]);
        assert_eq!(declared("awaited", true), [DeclaredReturn::NotResult]);
        assert_eq!(declared("future", true), [DeclaredReturn::NotResult]);
        assert_eq!(declared("free", true), [DeclaredReturn::Unknown]);
        assert_eq!(declared("boxed", true), [DeclaredReturn::Unknown]);
        assert_eq!(declared("boxed", false), [DeclaredReturn::NotResult]);
    }

    #[test]
    fn helper_fns_keep_the_generics_of_their_owner() {
        let syntax_tree = syn::parse_file(
            "fn free() {}\nimpl<V> Cache<V> { fn get(&self) {} }\ntrait Tr<W> { fn tr() {} }",
        )
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        let owner_type_params = |name: &str| -> Option<Vec<String>> {
            file_index.helper_fns(name)[0]
                .owner_generics
                .map(|generics| {
                    generics
                        .type_params()
                        .map(|type_param| type_param.ident.to_string())
                        .collect()
                })
        };
        assert_eq!(owner_type_params("free"), None);
        assert_eq!(owner_type_params("get"), Some(vec!["V".to_owned()]));
        assert_eq!(owner_type_params("tr"), Some(vec!["W".to_owned()]));
    }

    #[test]
    fn alias_names_hold_every_type_alias_and_rename() {
        let syntax_tree = syn::parse_file(
            "type Outcome = Result<u8, E>;\ntype Pair = (u8, u8);\nuse crate::Ctx as Alias;\nuse \
             crate::Plain;",
        )
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        for (name, expected) in [
            ("Outcome", true),
            ("Pair", true),
            ("Alias", true),
            ("Ctx", false),
            ("Plain", false),
        ] {
            assert_eq!(file_index.is_alias_name(name), expected, "`{name}`");
        }
    }

    /// # Returns
    ///
    /// The binding of `name` in the module scope at `module_path` of `file_index`, as
    /// `import <path>` followed by ` rooted` or ` relative` if the import is, `declared` or
    /// `ambiguous`, or `none` if the scope doesn't bind it.
    fn bound(file_index: &FileIndex<'_>, module_path: &[&str], name: &str) -> String {
        let module_path: Vec<String> = module_path
            .iter()
            .map(|segment| (*segment).to_owned())
            .collect();
        match file_index
            .module_scope(&module_path)
            .and_then(|scope| scope.binding(name))
        {
            Some(Binding::Import { path, anchor }) => {
                let anchor = match anchor {
                    PathAnchor::Rooted => " rooted",
                    PathAnchor::Relative => " relative",
                    PathAnchor::Unanchored => "",
                };
                format!("import {path}{anchor}")
            }
            Some(Binding::Declared) => "declared".to_owned(),
            Some(Binding::Ambiguous) => "ambiguous".to_owned(),
            None => "none".to_owned(),
        }
    }

    #[test]
    fn use_trees_bind_the_names_they_import() {
        let syntax_tree = syn::parse_file(concat!(
            "use spider_core::JobState;\n",
            "use crate::storage::{self, Storage as Store, load as _};\n",
            "use super::db::Pool;\n",
            "use self::local::Cache;\n",
            "use ::serde::Deserialize;\n",
            "use crate::glob::*;\n",
            "use std::io::{self as stdio};\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        for (name, expected) in [
            ("JobState", "import spider_core::JobState"),
            ("storage", "import storage rooted"),
            ("Store", "import storage::Storage rooted"),
            ("Storage", "none"),
            ("load", "none"),
            ("_", "none"),
            ("Pool", "import db::Pool relative"),
            ("Cache", "import local::Cache relative"),
            ("Deserialize", "import serde::Deserialize rooted"),
            ("glob", "none"),
            ("stdio", "import std::io"),
        ] {
            assert_eq!(bound(&file_index, &[], name), expected, "`{name}`");
        }
        let root = file_index.module_scope(&[]).expect("a root scope");
        assert!(!root.inherits_parent());
    }

    #[test]
    fn declared_items_bind_their_names_and_twice_bound_names_are_ambiguous() {
        let syntax_tree = syn::parse_file(concat!(
            "fn load() {}\n",
            "struct Store;\n",
            "enum Kind {}\n",
            "union Bits { a: u8 }\n",
            "trait Loader {}\n",
            "type Alias = u8;\n",
            "const LIMIT: u8 = 1;\n",
            "static NAME: &str = \"\";\n",
            "mod storage;\n",
            "impl Store { fn method() {} }\n",
            "macro_rules! made { () => {} }\n",
            "use a::Twice;\n",
            "use b::Twice;\n",
            "use a::Same;\n",
            "use a::Same;\n",
            "use a::Clash;\n",
            "fn Clash() {}\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        for name in [
            "load", "Store", "Kind", "Bits", "Loader", "Alias", "LIMIT", "NAME", "storage",
        ] {
            assert_eq!(bound(&file_index, &[], name), "declared", "`{name}`");
        }
        for (name, expected) in [
            ("method", "none"),
            ("made", "none"),
            ("Twice", "ambiguous"),
            ("Same", "import a::Same"),
            ("Clash", "ambiguous"),
        ] {
            assert_eq!(bound(&file_index, &[], name), expected, "`{name}`");
        }
    }

    #[test]
    fn scopes_are_per_module_and_exclude_fn_bodies() {
        let syntax_tree = syn::parse_file(concat!(
            "use crate::a::load;\n",
            "fn run() {\n",
            "    use crate::c::Inner;\n",
            "    fn nested() {}\n",
            "}\n",
            "impl S { fn method() { use crate::d::Method; } }\n",
            "mod inner {\n",
            "    use crate::b::load;\n",
            "    mod deeper { fn deep() {} }\n",
            "}\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    use super::*;\n",
            "    use crate::fixtures::Fixture;\n",
            "}\n",
        ))
        .expect("valid file");
        let file_index = FileIndex::build(&syntax_tree);
        assert_eq!(bound(&file_index, &[], "load"), "import a::load rooted");
        assert_eq!(
            bound(&file_index, &["inner"], "load"),
            "import b::load rooted"
        );
        assert_eq!(bound(&file_index, &["inner"], "deeper"), "declared");
        assert_eq!(bound(&file_index, &["inner", "deeper"], "deep"), "declared");
        for name in ["Inner", "nested", "Method", "Fixture", "deep"] {
            assert_eq!(bound(&file_index, &[], name), "none", "`{name}`");
        }
        assert_eq!(
            bound(&file_index, &["tests"], "Fixture"),
            "import fixtures::Fixture rooted"
        );
        let scope = |path: &[&str]| {
            let path: Vec<String> = path.iter().map(|segment| (*segment).to_owned()).collect();
            file_index
                .module_scope(&path)
                .is_some_and(ModuleScope::inherits_parent)
        };
        assert!(scope(&["tests"]));
        assert!(!scope(&["inner"]));
    }

    #[test]
    fn closure_outcome_leaves_are_the_body_then_its_own_returns() {
        let leaves = |closure_text: &str| -> Vec<String> {
            let closure: syn::ExprClosure = syn::parse_str(closure_text).expect("valid closure");
            closure_outcome_leaves(&closure)
                .iter()
                .map(|leaf| quote::ToTokens::to_token_stream(leaf.expr).to_string())
                .collect()
        };
        assert_eq!(leaves("|e| Error::A(e)"), ["Error :: A (e)"]);
        assert_eq!(
            leaves("|e| { if c(&e) { return Error::A; } match e { X => Error::B, _ => e } }"),
            ["Error :: B", "e", "Error :: A"]
        );
        assert_eq!(
            leaves("|e| { let f = || { return Error::A; }; f() }"),
            ["f ()"]
        );
    }
}
