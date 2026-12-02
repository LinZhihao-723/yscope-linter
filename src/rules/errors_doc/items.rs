//! The item walk: finds the fns whose `# Errors` section can be checked, with the impl or trait
//! context their paths are matched in.

use std::collections::HashMap;

use syn::spanned::Spanned;
use syn::visit::Visit;

use crate::line_ranges::LineSpan;
use crate::rules::errors_doc::known_apis;
use crate::rules::errors_doc::symbol::SymbolScope;
use crate::syntax::patterns;
use crate::syntax::span;
use crate::syntax::symbol_path::SymbolPath;
use crate::syntax::symbol_path::WrittenPath;
use crate::syntax::test_code;
use crate::syntax::types::ErrorFreeReturn;
use crate::syntax::types::error_free_return;
use crate::syntax::types::is_result_path;
use crate::syntax::types::peel_type_parens;
use crate::syntax::types::type_last_segment;

/// A fn that returns a `Result` and isn't test code.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
pub struct FnItem<'ast> {
    pub name: String,
    pub attrs: &'ast [syn::Attribute],

    /// The block whose errors leave the fn: the fn's block, or the `async` block that a fn
    /// returning `impl Future<Output = Result<..>>` ends with. A trait fn without a default body
    /// has none.
    pub block: Option<&'ast syn::Block>,

    /// Whether the fn is a trait method declaration without a default body, whose `# Errors`
    /// section is a contract.
    pub is_declaration: bool,

    /// The names of the fn's parameters that are plain identifiers.
    pub param_names: Vec<String>,

    /// The names that the fn's parameters bind with other patterns, such as `cb` of
    /// `(cb, _x): (Cb, u32)`.
    pub pattern_param_names: Vec<String>,

    /// The names of the parameters among [`Self::param_names`] whose type is callable or a future,
    /// as [`is_callable_type`] decides.
    pub callable_params: Vec<String>,

    /// The outputs that the callable bounds of each of [`Self::callable_params`] declare, as
    /// [`callable_outputs`] finds them, by the parameter's name.
    pub callable_param_outputs: HashMap<String, Vec<CallableOutput<'ast>>>,

    pub scope: SymbolScope,

    /// The names of the inline modules around the fn, outermost first.
    pub module_path: Vec<String>,

    /// Whether the fn is an associated fn of an impl or a trait, so an unqualified call can't call
    /// it.
    pub is_associated: bool,

    /// The last segment of the self type of the impl the fn is a method of, or [`None`] outside an
    /// impl, for a self type that isn't a path, or for a self type that is a type parameter of the
    /// impl.
    pub impl_self_type: Option<String>,

    /// The last segment of the self type of the trait impl the fn is a method of, or [`None`]
    /// outside a trait impl, for a self type that isn't a path, or for a self type that is a type
    /// parameter of the impl.
    pub trait_impl_self_type: Option<String>,

    /// The self type of the impl the fn is a method of, as written, or [`None`] outside an impl,
    /// for a self type that isn't a path, or for a self type that is a type parameter of the impl.
    pub self_type_path: Option<WrittenPath>,

    /// The trait that the fn's impl implements, as written, or the name of the trait that declares
    /// the fn, or [`None`] outside a trait and a trait impl.
    pub trait_path: Option<WrittenPath>,

    /// The error type of the returned `Result`, as `own_error_type` finds it, with `Self` spelled
    /// as the impl's self type.
    pub own_error_type: Option<SymbolPath>,

    /// Whether the fn is an `anyhow` fn: its own error type is `anyhow::Error`.
    pub is_anyhow: bool,

    /// The lines from the fn's first attribute or doc line to its closing brace.
    pub anchor: LineSpan,

    /// The lines from the fn's first attribute or doc line through its `fn` keyword.
    pub header: LineSpan,
}

/// A fn whose return type can't carry an error, as [`error_free_return`] decides, and isn't test
/// code.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
pub struct UnfailingFn<'ast> {
    pub name: String,
    pub attrs: &'ast [syn::Attribute],
    pub returns: ErrorFreeReturn,

    /// The lines from the fn's first attribute or doc line to its closing brace.
    pub anchor: LineSpan,

    /// The lines from the fn's first attribute or doc line through its `fn` keyword.
    pub header: LineSpan,
}

/// The output that a callable bound of a parameter declares.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
pub enum CallableOutput<'ast> {
    /// A `Fn`, `FnMut` or `FnOnce` bound or a fn pointer, whose call returns `output`.
    Call { output: &'ast syn::ReturnType },

    /// An `AsyncFn`, `AsyncFnMut` or `AsyncFnOnce` bound, whose call returns a future of `output`.
    AsyncCall { output: &'ast syn::ReturnType },

    /// A `Future` or an `IntoFuture` bound, or a callable bound written without parentheses.
    Unknown,
}

/// Collects every fn of `syntax_tree` that returns a `Result` or an `impl Future` of a `Result`:
/// free fns, inherent and trait impl methods, and trait methods with or without a default body,
/// including fns nested in other fns.
///
/// If `skip_tests` is set, these are skipped:
///
/// * Fns with an attribute whose last path segment is `test`, such as `#[tokio::test]`.
/// * Items with `#[cfg(test)]`, including whole modules and impl blocks.
///
/// # Returns
///
/// The collected fns, in source order.
pub fn collect(syntax_tree: &syn::File, skip_tests: bool) -> Vec<FnItem<'_>> {
    walk(syntax_tree, skip_tests).fn_items
}

/// Collects every fn of `syntax_tree` whose return type can't carry an error, as
/// [`error_free_return`] decides, among the fns that [`collect`] walks, skipping test code as it
/// does if `skip_tests` is set.
///
/// # Returns
///
/// The collected fns, in source order.
pub fn collect_unfailing(syntax_tree: &syn::File, skip_tests: bool) -> Vec<UnfailingFn<'_>> {
    walk(syntax_tree, skip_tests).unfailing_fns
}

/// The impl or trait an item is nested in.
#[derive(Debug, Clone, Default)]
struct ItemContext {
    self_names: Vec<String>,
    generic_params: Vec<String>,
    is_associated: bool,

    /// The last segment of the impl's self type, unless it is a type parameter of the impl.
    impl_self_type: Option<String>,

    trait_impl_self_type: Option<String>,

    /// The impl's self type as written, unless it is a type parameter of the impl.
    self_type_path: Option<WrittenPath>,

    /// The implemented trait as written, or the enclosing trait's name.
    trait_path: Option<WrittenPath>,
}

/// The `syn` visitor that collects [`FnItem`]s.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree being walked.
struct ItemWalker<'ast> {
    skip_tests: bool,

    /// Whether each module around the current item imports `anyhow::Result` with a `use` item,
    /// without renaming it: the file first, then the inline modules, innermost last.
    module_imports: Vec<bool>,

    /// The names of the inline modules around the current item, outermost first.
    module_path: Vec<String>,

    context_stack: Vec<ItemContext>,
    fn_items: Vec<FnItem<'ast>>,
    unfailing_fns: Vec<UnfailingFn<'ast>>,
}

impl<'ast> ItemWalker<'ast> {
    /// # Returns
    ///
    /// Whether an item with `attrs` is `#[cfg(test)]` code that the walk skips.
    fn is_skipped_test_code(&self, attrs: &[syn::Attribute]) -> bool {
        self.skip_tests && test_code::has_cfg_test(attrs)
    }

    /// Records a fn whose item isn't skipped test code, in the innermost item context:
    ///
    /// * A `#[test]` fn is skipped if tests are skipped.
    /// * A fn whose return type can't carry an error, as [`error_free_return`] decides, is an
    ///   [`UnfailingFn`].
    /// * Any other fn whose return type isn't a `Result` path or an `impl Future` of one is
    ///   skipped.
    /// * The errors of a fn returning an `impl Future` leave it through the `async` block its body
    ///   ends with. Without such a block, the fn's body isn't scanned.
    /// * The fn's anchor and header are found by [`fn_lines`].
    ///
    /// # Panics
    ///
    /// Panics if the fn's closing brace or `fn` keyword comes before its first attribute, which
    /// `syn` spans rule out.
    fn add_fn(
        &mut self,
        attrs: &'ast [syn::Attribute],
        sig: &'ast syn::Signature,
        block: Option<&'ast syn::Block>,
    ) {
        if self.skip_tests && attrs.iter().any(test_code::is_test_attribute) {
            return;
        }
        let Some((result_path, is_future)) = result_return_path(&sig.output) else {
            if let Some(returns) = error_free_return(&sig.output) {
                let (anchor, header) = fn_lines(attrs, sig, block);
                self.unfailing_fns.push(UnfailingFn {
                    name: sig.ident.to_string(),
                    attrs,
                    returns,
                    anchor,
                    header,
                });
            }
            return;
        };
        let scanned_block = if is_future {
            block.and_then(async_tail_block)
        } else {
            block
        };
        let context = self.context_stack.last().cloned().unwrap_or_default();
        let generic_params = context.generic_params.into_iter().chain(
            sig.generics
                .type_params()
                .map(|type_param| type_param.ident.to_string()),
        );
        let (anchor, header) = fn_lines(attrs, sig, block);
        let typed_params: Vec<(String, &syn::Type)> = sig
            .inputs
            .iter()
            .filter_map(|input| match input {
                syn::FnArg::Typed(pat_type) => match &*pat_type.pat {
                    syn::Pat::Ident(pat_ident) => {
                        Some((pat_ident.ident.to_string(), &*pat_type.ty))
                    }
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        let callable_type_params = callable_type_params(&sig.generics);
        let callable_inputs: Vec<&(String, &syn::Type)> = typed_params
            .iter()
            .filter(|(_, ty)| is_callable_type(ty, &callable_type_params))
            .collect();
        let callable_param_outputs = callable_inputs
            .iter()
            .map(|(name, ty)| (name.clone(), callable_outputs(ty, &sig.generics)))
            .collect();
        let callable_params = callable_inputs
            .into_iter()
            .map(|(name, _)| name.clone())
            .collect();
        let param_names = typed_params.into_iter().map(|(name, _)| name).collect();
        let pattern_param_names = sig
            .inputs
            .iter()
            .filter_map(|input| match input {
                syn::FnArg::Typed(pat_type) if !matches!(&*pat_type.pat, syn::Pat::Ident(_)) => {
                    Some(patterns::idents(&pat_type.pat))
                }
                _ => None,
            })
            .flatten()
            .collect();
        let imports_anyhow_result = self.module_imports.iter().any(|imports| *imports);
        let own_error_type = own_error_type(result_path, imports_anyhow_result).map(|error_type| {
            match &context.impl_self_type {
                Some(self_type) if error_type == SymbolPath::single("Self") => {
                    SymbolPath::single(self_type)
                }
                _ => error_type,
            }
        });
        let is_anyhow = own_error_type.as_ref() == Some(&SymbolPath::anyhow_error());
        self.fn_items.push(FnItem {
            name: sig.ident.to_string(),
            attrs,
            block: scanned_block,
            is_declaration: block.is_none(),
            param_names,
            pattern_param_names,
            callable_params,
            callable_param_outputs,
            scope: SymbolScope::new(context.self_names, generic_params),
            module_path: self.module_path.clone(),
            is_associated: context.is_associated,
            impl_self_type: context.impl_self_type,
            trait_impl_self_type: context.trait_impl_self_type,
            self_type_path: context.self_type_path,
            trait_path: context.trait_path,
            own_error_type,
            is_anyhow,
            anchor,
            header,
        });
    }

    /// Runs `visit` with `context` as the innermost item context.
    fn with_context(&mut self, context: ItemContext, visit: impl FnOnce(&mut Self)) {
        self.context_stack.push(context);
        visit(self);
        self.context_stack.pop();
    }
}

impl<'ast> Visit<'ast> for ItemWalker<'ast> {
    fn visit_item_mod(&mut self, item_mod: &'ast syn::ItemMod) {
        if self.is_skipped_test_code(&item_mod.attrs) {
            return;
        }
        let imports = item_mod
            .content
            .as_ref()
            .is_some_and(|(_, items)| imports_anyhow_result(items));
        self.module_imports.push(imports);
        self.module_path.push(item_mod.ident.to_string());
        syn::visit::visit_item_mod(self, item_mod);
        self.module_path.pop();
        self.module_imports.pop();
    }

    fn visit_item_impl(&mut self, item_impl: &'ast syn::ItemImpl) {
        if self.is_skipped_test_code(&item_impl.attrs) {
            return;
        }
        let mut self_names: Vec<String> =
            type_last_segment(&item_impl.self_ty).into_iter().collect();
        if let Some((trait_path, _)) = &item_impl.trait_
            && let Some(trait_segment) = trait_path.segments.last()
        {
            self_names.push(trait_segment.ident.to_string());
        }
        let generic_params = type_param_names(&item_impl.generics);
        let impl_self_type = type_last_segment(&item_impl.self_ty)
            .filter(|self_type| !generic_params.contains(self_type));
        let trait_impl_self_type = item_impl
            .trait_
            .as_ref()
            .and_then(|_| impl_self_type.clone());
        let self_type_path = match peel_type_parens(&item_impl.self_ty) {
            syn::Type::Path(type_path) if type_path.qself.is_none() && impl_self_type.is_some() => {
                WrittenPath::from_syn_path(&type_path.path)
            }
            _ => None,
        };
        let trait_path = item_impl
            .trait_
            .as_ref()
            .and_then(|(trait_path, _)| WrittenPath::from_syn_path(trait_path));
        let context = ItemContext {
            self_names,
            generic_params,
            is_associated: true,
            impl_self_type,
            trait_impl_self_type,
            self_type_path,
            trait_path,
        };
        self.with_context(context, |item_walker| {
            syn::visit::visit_item_impl(item_walker, item_impl);
        });
    }

    fn visit_item_trait(&mut self, item_trait: &'ast syn::ItemTrait) {
        if self.is_skipped_test_code(&item_trait.attrs) {
            return;
        }
        let context = ItemContext {
            self_names: vec![item_trait.ident.to_string()],
            generic_params: type_param_names(&item_trait.generics),
            is_associated: true,
            impl_self_type: None,
            trait_impl_self_type: None,
            self_type_path: None,
            trait_path: Some(WrittenPath {
                path: SymbolPath::single(&item_trait.ident.to_string()),
                is_rooted: false,
            }),
        };
        self.with_context(context, |item_walker| {
            syn::visit::visit_item_trait(item_walker, item_trait);
        });
    }

    fn visit_item_fn(&mut self, item_fn: &'ast syn::ItemFn) {
        if self.is_skipped_test_code(&item_fn.attrs) {
            return;
        }
        self.add_fn(&item_fn.attrs, &item_fn.sig, Some(&item_fn.block));
        self.with_context(ItemContext::default(), |item_walker| {
            syn::visit::visit_item_fn(item_walker, item_fn);
        });
    }

    fn visit_impl_item_fn(&mut self, impl_item_fn: &'ast syn::ImplItemFn) {
        if self.is_skipped_test_code(&impl_item_fn.attrs) {
            return;
        }
        self.add_fn(
            &impl_item_fn.attrs,
            &impl_item_fn.sig,
            Some(&impl_item_fn.block),
        );
        self.with_context(ItemContext::default(), |item_walker| {
            syn::visit::visit_impl_item_fn(item_walker, impl_item_fn);
        });
    }

    fn visit_trait_item_fn(&mut self, trait_item_fn: &'ast syn::TraitItemFn) {
        if self.is_skipped_test_code(&trait_item_fn.attrs) {
            return;
        }
        self.add_fn(
            &trait_item_fn.attrs,
            &trait_item_fn.sig,
            trait_item_fn.default.as_ref(),
        );
        self.with_context(ItemContext::default(), |item_walker| {
            syn::visit::visit_trait_item_fn(item_walker, trait_item_fn);
        });
    }
}

/// Finds the lines of a fn with `attrs`, `sig` and `block`: its anchor runs from its first
/// attribute or doc line to its closing brace, or to the start of its signature without a block,
/// and its header ends at its `fn` keyword.
///
/// # Returns
///
/// A tuple containing:
///
/// * The fn's anchor.
/// * The fn's header.
///
/// # Panics
///
/// Panics if the fn's closing brace or `fn` keyword comes before its first attribute, which `syn`
/// spans rule out.
fn fn_lines(
    attrs: &[syn::Attribute],
    sig: &syn::Signature,
    block: Option<&syn::Block>,
) -> (LineSpan, LineSpan) {
    let fn_line = span::start_position(sig.fn_token.span).line;
    let first_line = attrs
        .iter()
        .map(|attr| span::start_position(attr.pound_token.span).line)
        .chain(std::iter::once(fn_line))
        .min()
        .unwrap_or(fn_line);
    let last_line = block
        .map_or_else(
            || span::start_position(sig.span()).line,
            |block| span::end_line(block.brace_token.span.close()),
        )
        .max(fn_line);
    (
        LineSpan::new(first_line, last_line).expect("a fn ends after it starts"),
        LineSpan::new(first_line, fn_line).expect("a fn's attributes precede it"),
    )
}

/// # Returns
///
/// The names of the type parameters of `generics` that a bound of [`known_apis::CALLABLE_TRAITS`]
/// constrains, inline or in the `where` clause.
fn callable_type_params(generics: &syn::Generics) -> Vec<String> {
    let mut names: Vec<String> = generics
        .type_params()
        .filter(|type_param| type_param.bounds.iter().any(is_callable_bound))
        .map(|type_param| type_param.ident.to_string())
        .collect();
    let where_predicates = generics
        .where_clause
        .iter()
        .flat_map(|where_clause| &where_clause.predicates);
    for predicate in where_predicates {
        if let syn::WherePredicate::Type(predicate_type) = predicate
            && predicate_type.bounds.iter().any(is_callable_bound)
            && let syn::Type::Path(type_path) = &predicate_type.bounded_ty
            && let Some(ident) = type_path.path.get_ident()
        {
            names.push(ident.to_string());
        }
    }
    names
}

/// # Returns
///
/// Whether `bound` is a trait bound whose last segment is one of [`known_apis::CALLABLE_TRAITS`].
fn is_callable_bound(bound: &syn::TypeParamBound) -> bool {
    match bound {
        syn::TypeParamBound::Trait(trait_bound) => {
            trait_bound.path.segments.last().is_some_and(|segment| {
                known_apis::CALLABLE_TRAITS
                    .iter()
                    .any(|name| segment.ident == name)
            })
        }
        _ => false,
    }
}

/// Decides whether a parameter of type `ty` is callable or a future:
///
/// * A fn pointer.
/// * An `impl` or `dyn` type with a bound of [`known_apis::CALLABLE_TRAITS`].
/// * One of `callable_type_params`.
/// * A reference, `Box` or `Pin` of any of these.
///
/// # Returns
///
/// Whether the type is callable.
fn is_callable_type(ty: &syn::Type, callable_type_params: &[String]) -> bool {
    match peel_type_parens(ty) {
        syn::Type::FnPtr(_) => true,
        syn::Type::ImplTrait(type_impl_trait) => {
            type_impl_trait.bounds.iter().any(is_callable_bound)
        }
        syn::Type::TraitObject(type_trait_object) => {
            type_trait_object.bounds.iter().any(is_callable_bound)
        }
        syn::Type::Reference(type_reference) => {
            is_callable_type(&type_reference.elem, callable_type_params)
        }
        syn::Type::Path(type_path) => {
            if let Some(ident) = type_path.path.get_ident() {
                return callable_type_params.iter().any(|name| ident == name);
            }
            let Some(last_segment) = type_path.path.segments.last() else {
                return false;
            };
            let syn::PathArguments::AngleBracketed(arguments) = &last_segment.arguments else {
                return false;
            };
            (last_segment.ident == "Box" || last_segment.ident == "Pin")
                && arguments.args.iter().any(|argument| {
                    matches!(
                        argument,
                        syn::GenericArgument::Type(inner)
                            if is_callable_type(inner, callable_type_params)
                    )
                })
        }
        _ => false,
    }
}

/// Finds the outputs that the callable bounds of a parameter of type `ty` declare, where the type
/// parameters of `generics` are bound inline or in the `where` clause:
///
/// * A fn pointer declares its output.
/// * A `Fn*` or `AsyncFn*` bound of an `impl` or `dyn` type, or of a type parameter, declares its
///   parenthesized output, and a `Future` or an `IntoFuture` bound an unknown one, as
///   [`bound_output`] finds them.
/// * A reference, `Box` or `Pin` declares the outputs of the types it holds.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
///
/// # Returns
///
/// The outputs, one for each callable bound.
fn callable_outputs<'ast>(
    ty: &'ast syn::Type,
    generics: &'ast syn::Generics,
) -> Vec<CallableOutput<'ast>> {
    match peel_type_parens(ty) {
        syn::Type::FnPtr(type_fn_ptr) => vec![CallableOutput::Call {
            output: &type_fn_ptr.output,
        }],
        syn::Type::ImplTrait(type_impl_trait) => type_impl_trait
            .bounds
            .iter()
            .filter_map(bound_output)
            .collect(),
        syn::Type::TraitObject(type_trait_object) => type_trait_object
            .bounds
            .iter()
            .filter_map(bound_output)
            .collect(),
        syn::Type::Reference(type_reference) => callable_outputs(&type_reference.elem, generics),
        syn::Type::Path(type_path) => {
            if let Some(ident) = type_path.path.get_ident() {
                return type_param_bounds(ident, generics)
                    .filter_map(bound_output)
                    .collect();
            }
            let Some(last_segment) = type_path.path.segments.last() else {
                return Vec::new();
            };
            let syn::PathArguments::AngleBracketed(arguments) = &last_segment.arguments else {
                return Vec::new();
            };
            if last_segment.ident != "Box" && last_segment.ident != "Pin" {
                return Vec::new();
            }
            arguments
                .args
                .iter()
                .flat_map(|argument| match argument {
                    syn::GenericArgument::Type(inner) => callable_outputs(inner, generics),
                    _ => Vec::new(),
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the fn is in.
///
/// # Returns
///
/// The bounds of the type parameter `ident` of `generics`, inline and in the `where` clause.
fn type_param_bounds<'ast>(
    ident: &syn::Ident,
    generics: &'ast syn::Generics,
) -> impl Iterator<Item = &'ast syn::TypeParamBound> {
    let inline = generics
        .type_params()
        .filter(move |type_param| type_param.ident == *ident)
        .flat_map(|type_param| &type_param.bounds);
    let in_where = generics
        .where_clause
        .iter()
        .flat_map(|where_clause| &where_clause.predicates)
        .filter_map(move |predicate| match predicate {
            syn::WherePredicate::Type(predicate_type)
                if matches!(
                    &predicate_type.bounded_ty,
                    syn::Type::Path(type_path) if type_path.path.is_ident(ident)
                ) =>
            {
                Some(&predicate_type.bounds)
            }
            _ => None,
        })
        .flatten();
    inline.chain(in_where)
}

/// # Returns
///
/// The output that `bound` declares if it is one of [`known_apis::CALLABLE_TRAITS`]: unknown for
/// `Future` and `IntoFuture`, and the parenthesized output of a `Fn*` or `AsyncFn*` bound, or
/// [`None`] for any other bound.
fn bound_output(bound: &syn::TypeParamBound) -> Option<CallableOutput<'_>> {
    if !is_callable_bound(bound) {
        return None;
    }
    let syn::TypeParamBound::Trait(trait_bound) = bound else {
        return None;
    };
    let last_segment = trait_bound.path.segments.last()?;
    let syn::PathArguments::Parenthesized(arguments) = &last_segment.arguments else {
        return Some(CallableOutput::Unknown);
    };
    let output = &arguments.output;
    if last_segment.ident.to_string().starts_with("Async") {
        Some(CallableOutput::AsyncCall { output })
    } else {
        Some(CallableOutput::Call { output })
    }
}

/// Finds the `Result` path a fn returns:
///
/// * Its return type, if that is a path whose last segment ends with `Result`, such as `Result`,
///   `anyhow::Result` or `DbResult`.
/// * The `Output` of an `impl Future<Output = ..>` return type that is such a path.
///
/// # Returns
///
/// The path, and whether it is the `Output` of an `impl Future`, or [`None`] if the fn returns
/// neither.
fn result_return_path(output: &syn::ReturnType) -> Option<(&syn::Path, bool)> {
    let syn::ReturnType::Type(_, return_type) = output else {
        return None;
    };
    match peel_type_parens(return_type) {
        syn::Type::Path(type_path) => {
            is_result_path(&type_path.path).then_some((&type_path.path, false))
        }
        syn::Type::ImplTrait(type_impl_trait) => type_impl_trait
            .bounds
            .iter()
            .find_map(|bound| match bound {
                syn::TypeParamBound::Trait(trait_bound) => future_output(&trait_bound.path),
                _ => None,
            })
            .map(|path| (path, true)),
        _ => None,
    }
}

/// # Returns
///
/// The `Output` of a `Future<Output = ..>` bound if it is a `Result` path, or [`None`] otherwise.
fn future_output(bound_path: &syn::Path) -> Option<&syn::Path> {
    let last_segment = bound_path.segments.last()?;
    if last_segment.ident != "Future" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(arguments) = &last_segment.arguments else {
        return None;
    };
    arguments.args.iter().find_map(|argument| match argument {
        syn::GenericArgument::AssocType(assoc_type) if assoc_type.ident == "Output" => {
            match peel_type_parens(&assoc_type.ty) {
                syn::Type::Path(type_path) if is_result_path(&type_path.path) => {
                    Some(&type_path.path)
                }
                _ => None,
            }
        }
        _ => None,
    })
}

/// # Returns
///
/// The block of the `async` block that `block` ends with, or [`None`] if it ends with none.
fn async_tail_block(block: &syn::Block) -> Option<&syn::Block> {
    match block.stmts.last() {
        Some(syn::Stmt::Expr(syn::Expr::Async(expr_async), None)) => Some(&expr_async.block),
        _ => None,
    }
}

/// # Returns
///
/// The error type a `Result` path names: its second generic argument, or `anyhow::Error` for a
/// one-argument `anyhow::Result`, or for a one-argument `Result` if `imports_anyhow_result` is set.
/// A type alias, such as `type Result<T> = anyhow::Result<T>`, isn't resolved.
fn own_error_type(result_path: &syn::Path, imports_anyhow_result: bool) -> Option<SymbolPath> {
    let last_segment = result_path.segments.last()?;
    let syn::PathArguments::AngleBracketed(arguments) = &last_segment.arguments else {
        return None;
    };
    let mut type_arguments = arguments.args.iter().filter_map(|argument| match argument {
        syn::GenericArgument::Type(argument_type) => Some(argument_type),
        _ => None,
    });
    match type_arguments.nth(1).map(peel_type_parens) {
        Some(syn::Type::Path(type_path)) => SymbolPath::from_syn_path(&type_path.path),
        Some(_) => None,
        None => {
            let is_anyhow_result = match result_path.segments.len() {
                1 => imports_anyhow_result && last_segment.ident == "Result",
                _ => result_path
                    .segments
                    .first()
                    .is_some_and(|segment| segment.ident == "anyhow"),
            };
            is_anyhow_result.then(SymbolPath::anyhow_error)
        }
    }
}

/// # Returns
///
/// Whether a `use` item among `items`, outside the inline modules among them, imports
/// `anyhow::Result` under its own name, such as `use anyhow::Result;` or
/// `use anyhow::{Context, Result};`.
fn imports_anyhow_result(items: &[syn::Item]) -> bool {
    items.iter().any(|item| match item {
        syn::Item::Use(item_use) => use_tree_imports_anyhow_result(&item_use.tree, &[]),
        _ => false,
    })
}

/// # Returns
///
/// Whether `tree`, under the path `prefix`, imports `anyhow::Result` under its own name.
fn use_tree_imports_anyhow_result(tree: &syn::UseTree, prefix: &[String]) -> bool {
    match tree {
        syn::UseTree::Path(use_path) => {
            let mut prefix = prefix.to_vec();
            prefix.push(use_path.ident.to_string());
            use_tree_imports_anyhow_result(&use_path.tree, &prefix)
        }
        syn::UseTree::Name(use_name) => {
            use_name.ident == "Result" && matches!(prefix, [anyhow] if anyhow == "anyhow")
        }
        syn::UseTree::Group(use_group) => use_group
            .items
            .iter()
            .any(|item| use_tree_imports_anyhow_result(item, prefix)),
        syn::UseTree::Rename(_) | syn::UseTree::Glob(_) => false,
    }
}

/// # Returns
///
/// The names of the type parameters of `generics`.
fn type_param_names(generics: &syn::Generics) -> Vec<String> {
    generics
        .type_params()
        .map(|type_param| type_param.ident.to_string())
        .collect()
}

/// # Returns
///
/// The item walker after it walks `syntax_tree`, skipping test code if `skip_tests` is set.
fn walk(syntax_tree: &syn::File, skip_tests: bool) -> ItemWalker<'_> {
    let mut item_walker = ItemWalker {
        skip_tests,
        module_imports: vec![imports_anyhow_result(&syntax_tree.items)],
        module_path: Vec::new(),
        context_stack: Vec::new(),
        fn_items: Vec::new(),
        unfailing_fns: Vec::new(),
    };
    item_walker.visit_file(syntax_tree);
    item_walker
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fn_names(source_text: &str, skip_tests: bool) -> Vec<String> {
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        collect(&syntax_tree, skip_tests)
            .into_iter()
            .map(|fn_item| fn_item.name)
            .collect()
    }

    #[test]
    fn result_fns_of_every_item_kind_are_collected() {
        let source_text = "fn free() -> Result<(), E> { Ok(()) }\nfn unit() {}\nfn opt() -> \
                           Option<u8> { None }\nimpl S { fn inherent(&self) -> io::Result<()> { \
                           fn nested() -> DbResult<()> { Ok(()) } Ok(()) } }\nimpl T for S { fn \
                           implemented() -> anyhow::Result<()> { Ok(()) } }\ntrait T { fn \
                           provided() -> Result<(), E> { Ok(()) } fn required() -> Result<(), E>; \
                           }";
        assert_eq!(
            fn_names(source_text, false),
            [
                "free",
                "inherent",
                "nested",
                "implemented",
                "provided",
                "required"
            ]
        );
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let bodiless: Vec<String> = collect(&syntax_tree, false)
            .into_iter()
            .filter(|fn_item| fn_item.block.is_none())
            .map(|fn_item| fn_item.name)
            .collect();
        assert_eq!(bodiless, ["required"]);
    }

    #[test]
    fn fns_that_cant_fail_are_collected_apart_from_result_fns() {
        let source_text = concat!(
            "fn free() -> Result<(), E> { Ok(()) }\n",
            "/// Doc.\n",
            "fn unit() {\n    fn nested() -> ! { loop {} }\n}\n",
            "fn opt() -> Option<u8> { None }\n",
            "impl S { async fn run(&self) {} fn poll(&self) -> Poll<()> { Poll::Pending } }\n",
            "impl Drop for S { fn drop(&mut self) {} }\n",
            "trait T { fn fail(&self); fn future() -> impl Future<Output = ()>; }\n",
            "#[test]\nfn unit_test() {}\n",
            "#[cfg(test)]\nmod tests { fn helper() {} }\n",
        );
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let unfailing = |skip_tests: bool| -> Vec<String> {
            collect_unfailing(&syntax_tree, skip_tests)
                .into_iter()
                .map(|unfailing_fn| format!("{} {:?}", unfailing_fn.name, unfailing_fn.returns))
                .collect()
        };
        assert_eq!(
            unfailing(true),
            [
                "unit Nothing",
                "nested Never",
                "run Nothing",
                "drop Nothing",
                "fail Nothing",
                "future Nothing"
            ]
        );
        assert_eq!(
            unfailing(false),
            [
                "unit Nothing",
                "nested Never",
                "run Nothing",
                "drop Nothing",
                "fail Nothing",
                "future Nothing",
                "unit_test Nothing",
                "helper Nothing"
            ]
        );
        assert_eq!(fn_names(source_text, false), ["free"]);
        let unfailing_fns = collect_unfailing(&syntax_tree, true);
        assert_eq!(
            unfailing_fns[0].anchor,
            LineSpan::new(2, 5).expect("valid span")
        );
        assert_eq!(
            unfailing_fns[0].header,
            LineSpan::new(2, 3).expect("valid span")
        );
        assert_eq!(
            unfailing_fns[4].anchor,
            LineSpan::new(9, 9).expect("valid span")
        );
    }

    #[test]
    fn fns_marked_test_and_cfg_test_modules_are_skipped_only_if_tests_are_skipped() {
        let source_text = "#[test]\nfn unit_test() -> Result<(), E> { Ok(()) \
                           }\n#[tokio::test]\nasync fn async_test() -> Result<(), E> { Ok(()) \
                           }\n#[cfg(test)]\nmod tests { fn helper() -> Result<(), E> { Ok(()) } \
                           }\nfn kept() -> Result<(), E> { Ok(()) }";
        assert_eq!(fn_names(source_text, true), ["kept"]);
        assert_eq!(
            fn_names(source_text, false),
            ["unit_test", "async_test", "helper", "kept"]
        );
    }

    #[test]
    fn fn_items_record_their_inline_module_path() {
        let source_text = concat!(
            "fn root() -> Result<(), E> { Ok(()) }\n",
            "mod inner {\n",
            "    impl S { fn method(&self) -> Result<(), E> { fn local() -> Result<(), E> { \n",
            "        Ok(()) } Ok(()) } }\n",
            "    mod deeper { fn deep() -> Result<(), E> { Ok(()) } }\n",
            "    #[cfg(test)]\n",
            "    mod tests { fn helper() -> Result<(), E> { Ok(()) } }\n",
            "    fn after() -> Result<(), E> { Ok(()) }\n",
            "}\n",
        );
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let module_paths = |skip_tests: bool| -> Vec<String> {
            collect(&syntax_tree, skip_tests)
                .into_iter()
                .map(|fn_item| format!("{} {}", fn_item.name, fn_item.module_path.join("::")))
                .collect()
        };
        assert_eq!(
            module_paths(false),
            [
                "root ",
                "method inner",
                "local inner",
                "deep inner::deeper",
                "helper inner::tests",
                "after inner"
            ]
        );
        assert_eq!(
            module_paths(true),
            [
                "root ",
                "method inner",
                "local inner",
                "deep inner::deeper",
                "after inner"
            ]
        );
    }

    #[test]
    fn own_error_type_scope_and_spans_are_recorded() {
        let source_text = "impl<StorageType> Trait for Server<StorageType> {\n    /// Doc.\n    \
                           #[inline]\n    fn run<Item>(&self)\n        -> Result<(), CacheError> \
                           {\n        Ok(())\n    }\n}\nfn any() -> anyhow::Result<()> { Ok(()) }";
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let fn_items = collect(&syntax_tree, false);
        let run = &fn_items[0];
        assert_eq!(run.own_error_type, SymbolPath::parse("CacheError"));
        assert_eq!(run.anchor, LineSpan::new(2, 7).expect("valid span"));
        assert_eq!(run.header, LineSpan::new(2, 4).expect("valid span"));
        let self_path = SymbolPath::parse("Self::load").expect("valid path");
        for qualified in ["Server::load", "Trait::load"] {
            let path = SymbolPath::parse(qualified).expect("valid path");
            assert!(
                run.scope.matches_exactly(&self_path, &path),
                "`{qualified}`"
            );
        }
        for generic in ["StorageType::new", "Item::new"] {
            let path = SymbolPath::parse(generic).expect("valid path");
            assert_eq!(run.scope.normalize(path).to_string(), "new");
        }
        assert!(run.is_associated);
        assert_eq!(fn_items[1].own_error_type, Some(SymbolPath::anyhow_error()));
        assert!(!fn_items[1].is_associated);
        let self_error_tree = syn::parse_file(
            "impl Error {\n    fn new() -> Result<(), Self> { Ok(()) }\n}\ntrait Parse {\n    fn \
             parse() -> Result<(), Self>;\n}",
        )
        .expect("valid file");
        let self_error_fns = collect(&self_error_tree, false);
        assert_eq!(self_error_fns[0].own_error_type, SymbolPath::parse("Error"));
        assert_eq!(self_error_fns[1].own_error_type, SymbolPath::parse("Self"));
    }

    #[test]
    fn impl_future_fns_are_collected_with_their_async_tail_as_the_block() {
        let source_text = "fn future() -> impl Future<Output = Result<(), E>> + Send { let x = 1; \
                           async move { Ok(()) } }\nfn opaque() -> impl Future<Output = \
                           Result<(), E>> { ready(Ok(())) }\nfn other() -> impl Future<Output = \
                           u8> { async { 1 } }";
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let fn_items = collect(&syntax_tree, false);
        let blocks: Vec<(String, usize)> = fn_items
            .iter()
            .map(|fn_item| {
                let num_stmts = fn_item.block.map_or(0, |block| block.stmts.len());
                (fn_item.name.clone(), num_stmts)
            })
            .collect();
        assert_eq!(blocks, [("future".to_owned(), 1), ("opaque".to_owned(), 0)]);
        assert_eq!(fn_items[0].own_error_type, SymbolPath::parse("E"));
    }

    #[test]
    fn anyhow_fns_are_detected() {
        let anyhow_fns = |source_text: &str| -> Vec<(String, bool)> {
            let syntax_tree = syn::parse_file(source_text).expect("valid file");
            collect(&syntax_tree, false)
                .into_iter()
                .map(|fn_item| (fn_item.name, fn_item.is_anyhow))
                .collect()
        };
        assert_eq!(
            anyhow_fns(
                "fn a() -> anyhow::Result<()> { Ok(()) }
fn b() -> Result<(), anyhow::Error> { Ok(()) }
fn c() -> Result<()> { Ok(()) }
fn d() -> Result<(), Error> { Ok(()) }"
            ),
            [
                ("a".to_owned(), true),
                ("b".to_owned(), true),
                ("c".to_owned(), false),
                ("d".to_owned(), false)
            ]
        );
        for import in [
            "use anyhow::Result;",
            "use anyhow::{Context, Result};",
            "use ::anyhow::{self, Result};",
        ] {
            let source_text = format!("{import}\nfn c() -> Result<()> {{ Ok(()) }}");
            assert_eq!(
                anyhow_fns(&source_text),
                [("c".to_owned(), true)],
                "`{import}`"
            );
        }
        for not_an_import in [
            "use anyhow::Result as R;",
            "use other::Result;",
            "type Result<T> = anyhow::Result<T>;",
            "use anyhow::*;",
        ] {
            let source_text = format!("{not_an_import}\nfn e() -> Result<()> {{ Ok(()) }}");
            assert_eq!(
                anyhow_fns(&source_text),
                [("e".to_owned(), false)],
                "`{not_an_import}`"
            );
        }
        assert_eq!(
            anyhow_fns(
                "use crate::error::Result;
fn f() -> Result<()> { Ok(()) }
mod other { type Result<T> = std::result::Result<T, E>; fn g() -> Result<()> { Ok(()) } }
mod inner { use anyhow::Result; fn h() -> Result<()> { Ok(()) } mod deeper { fn i() -> Result<()> \
                 { Ok(()) } } }
#[cfg(test)]
mod tests { use anyhow::Result; }"
            ),
            [
                ("f".to_owned(), false),
                ("g".to_owned(), false),
                ("h".to_owned(), true),
                ("i".to_owned(), true)
            ]
        );
        let syntax_tree =
            syn::parse_file("use anyhow::Result;\nfn f() -> Result<(), E> { Ok(()) }")
                .expect("valid file");
        let fn_items = collect(&syntax_tree, false);
        assert_eq!(fn_items[0].own_error_type, SymbolPath::parse("E"));
    }

    #[test]
    fn declarations_are_trait_fns_without_a_default_body() {
        let source_text = "trait T { fn required(&self) -> Result<(), E>; fn provided(&self) -> \
                           Result<(), E> { Ok(()) } }\nfn opaque() -> impl Future<Output = \
                           Result<(), E>> { ready(Ok(())) }";
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let declarations: Vec<(String, bool, bool)> = collect(&syntax_tree, false)
            .into_iter()
            .map(|fn_item| {
                (
                    fn_item.name,
                    fn_item.is_declaration,
                    fn_item.block.is_some(),
                )
            })
            .collect();
        assert_eq!(
            declarations,
            [
                ("required".to_owned(), true, false),
                ("provided".to_owned(), false, true),
                ("opaque".to_owned(), false, false)
            ]
        );
    }

    #[test]
    fn callable_parameters_are_recognized_by_their_types() {
        let source_text = "fn f<Call: FnMut() -> u8, Plain, Bounded>(a: impl FnOnce(), b: fn(u8), \
                           c: &dyn Fn(), d: Box<dyn Future<Output = ()>>, e: Call, f: Bounded, g: \
                           Plain, h: u8) -> Result<(), E> where Bounded: AsyncFnOnce() { Ok(()) }";
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let fn_items = collect(&syntax_tree, false);
        assert_eq!(fn_items[0].callable_params, ["a", "b", "c", "d", "e", "f"]);
        assert_eq!(
            fn_items[0].param_names,
            ["a", "b", "c", "d", "e", "f", "g", "h"]
        );
    }

    #[test]
    fn trait_impl_self_types_are_recorded_for_trait_impl_methods_only() {
        let source_text = "impl<T> Trait for Server<T> { fn a(&self) -> Result<(), E> { Ok(()) } \
                           }\nimpl Server { fn b(&self) -> Result<(), E> { Ok(()) } }\ntrait \
                           Trait { fn c(&self) -> Result<(), E> { Ok(()) } }\nimpl Trait for \
                           &Server { fn d(&self) -> Result<(), E> { Ok(()) } }\nimpl<T> Trait for \
                           T { fn e(&self) -> Result<(), E> { Ok(()) } }";
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let self_types: Vec<Option<String>> = collect(&syntax_tree, false)
            .into_iter()
            .map(|fn_item| fn_item.trait_impl_self_type)
            .collect();
        assert_eq!(
            self_types,
            [Some("Server".to_owned()), None, None, None, None]
        );
    }

    #[test]
    fn callable_param_outputs_are_found_in_every_callable_form() {
        use quote::ToTokens;

        let source_text = concat!(
            "fn f<Make: FnOnce() -> Ctx, Build, Run: AsyncFn() -> Ctx>(\n",
            "    make: Make,\n",
            "    build: Build,\n",
            "    run: Run,\n",
            "    unit: impl FnOnce(),\n",
            "    out: impl FnOnce() -> Ctx,\n",
            "    ptr: fn(u8) -> Ctx,\n",
            "    by_ref: &dyn Fn() -> Ctx,\n",
            "    boxed: Box<dyn Fn() -> Ctx>,\n",
            "    pinned: Pin<Box<dyn Future<Output = Ctx>>>,\n",
            "    fut: impl Future<Output = Ctx>,\n",
            "    plain: Ctx,\n",
            ") -> Result<(), E> where Build: Fn(u8) -> Ctx + Clone { Ok(()) }\n",
        );
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let fn_items = collect(&syntax_tree, false);
        let outputs = &fn_items[0].callable_param_outputs;
        let described = |name: &str| -> Vec<String> {
            outputs[name]
                .iter()
                .map(|callable_output| match callable_output {
                    CallableOutput::Call { output } => {
                        format!("call {}", output.to_token_stream())
                    }
                    CallableOutput::AsyncCall { output } => {
                        format!("async {}", output.to_token_stream())
                    }
                    CallableOutput::Unknown => "unknown".to_owned(),
                })
                .collect()
        };
        assert_eq!(described("make"), ["call -> Ctx"]);
        assert_eq!(described("build"), ["call -> Ctx"]);
        assert_eq!(described("run"), ["async -> Ctx"]);
        assert_eq!(described("unit"), ["call "]);
        assert_eq!(described("out"), ["call -> Ctx"]);
        assert_eq!(described("ptr"), ["call -> Ctx"]);
        assert_eq!(described("by_ref"), ["call -> Ctx"]);
        assert_eq!(described("boxed"), ["call -> Ctx"]);
        assert_eq!(described("pinned"), ["unknown"]);
        assert_eq!(described("fut"), ["unknown"]);
        assert!(!outputs.contains_key("plain"));
    }

    #[test]
    fn fn_items_record_their_self_type_and_trait_paths() {
        let source_text = concat!(
            "fn free() -> Result<(), E> { Ok(()) }\n",
            "impl crate::store::Store { fn inherent() -> Result<(), E> { Ok(()) } }\n",
            "impl Loader for Store<u8> { fn implemented() -> Result<(), E> { Ok(()) } }\n",
            "impl<T> super::Run for T { fn blanket() -> Result<(), E> { Ok(()) } }\n",
            "trait Loader { fn provided() -> Result<(), E> { Ok(()) } }\n",
        );
        let syntax_tree = syn::parse_file(source_text).expect("valid file");
        let written = |written_path: Option<&WrittenPath>| {
            written_path.map_or_else(
                || "-".to_owned(),
                |written_path| {
                    let rooted = if written_path.is_rooted {
                        " rooted"
                    } else {
                        ""
                    };
                    format!("{}{rooted}", written_path.path)
                },
            )
        };
        let paths: Vec<String> = collect(&syntax_tree, false)
            .iter()
            .map(|fn_item| {
                format!(
                    "{} {} {}",
                    fn_item.name,
                    written(fn_item.self_type_path.as_ref()),
                    written(fn_item.trait_path.as_ref())
                )
            })
            .collect();
        assert_eq!(
            paths,
            [
                "free - -",
                "inherent store::Store rooted -",
                "implemented Store Loader",
                "blanket - Run rooted",
                "provided - Loader",
            ]
        );
    }
}
