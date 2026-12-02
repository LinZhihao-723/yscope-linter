//! Reading what `syn` types name, as written in the source.

use syn::visit::Visit;

/// What a declared type tells about whether a value of it can be a `Result`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredReturn {
    /// The type is a path whose last segment ends with `Result`, as [`is_result_path`] decides.
    Result,

    /// The type can't be a `Result`.
    NotResult,

    /// The type may be a `Result` that the source doesn't show, such as an `Option`, an
    /// `impl Trait`, a type parameter or an alias.
    Unknown,
}

/// How a return type that can't carry an error ends the fn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorFreeReturn {
    /// The fn returns `()`, or a future of `()`.
    Nothing,

    /// The fn never returns, as `!` tells, or returns a future that never completes.
    Never,
}

/// Decides whether the return type `output` of a fn can't carry an error, by its syntax alone: no
/// return type and `()` return nothing, `!` never returns, and an `impl Future` whose `Output` is
/// one of these, as [`impl_future_output`] finds it, ends as that output does. An `async fn` has no
/// return type of its own, so its output is told the same way.
///
/// # Returns
///
/// How the fn ends, or [`None`] if the return type may carry an error, such as a `Result`, an
/// `Option`, an alias of `()`, a boxed future or an `impl Future` without an `Output`.
pub fn error_free_return(output: &syn::ReturnType) -> Option<ErrorFreeReturn> {
    match output {
        syn::ReturnType::Default => Some(ErrorFreeReturn::Nothing),
        syn::ReturnType::Type(_, ty) => error_free_type(ty),
    }
}

/// # Returns
///
/// `ty` without parentheses and invisible groups.
pub fn peel_type_parens(mut ty: &syn::Type) -> &syn::Type {
    loop {
        ty = match ty {
            syn::Type::Paren(type_paren) => &type_paren.elem,
            syn::Type::Group(type_group) => &type_group.elem,
            _ => return ty,
        };
    }
}

/// # Returns
///
/// The last segment of `ty` if it is a path, or [`None`] otherwise.
pub fn type_last_segment(ty: &syn::Type) -> Option<String> {
    match peel_type_parens(ty) {
        syn::Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// # Returns
///
/// The `Output` type of the first `Future<Output = ..>` bound of `ty` if `ty` is an `impl Trait`
/// type, or [`None`] otherwise.
pub fn impl_future_output(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::ImplTrait(type_impl_trait) = peel_type_parens(ty) else {
        return None;
    };
    type_impl_trait.bounds.iter().find_map(|bound| {
        let syn::TypeParamBound::Trait(trait_bound) = bound else {
            return None;
        };
        let last_segment = trait_bound.path.segments.last()?;
        if last_segment.ident != "Future" {
            return None;
        }
        let syn::PathArguments::AngleBracketed(arguments) = &last_segment.arguments else {
            return None;
        };
        arguments.args.iter().find_map(|argument| match argument {
            syn::GenericArgument::AssocType(assoc_type) if assoc_type.ident == "Output" => {
                Some(&assoc_type.ty)
            }
            _ => None,
        })
    })
}

/// # Returns
///
/// Whether `path`'s last segment ends with `Result`.
pub fn is_result_path(path: &syn::Path) -> bool {
    path.segments
        .last()
        .is_some_and(|segment| segment.ident.to_string().ends_with("Result"))
}

/// Classifies the return type `output` of a fn, a closure or a callable bound, as [`declared_type`]
/// classifies a type. A missing return type is `()`, which is no `Result`.
///
/// # Returns
///
/// What the return type tells.
pub fn declared_return(
    output: &syn::ReturnType,
    is_opaque_name: &dyn Fn(&syn::Ident) -> bool,
) -> DeclaredReturn {
    match output {
        syn::ReturnType::Default => DeclaredReturn::NotResult,
        syn::ReturnType::Type(_, ty) => declared_type(ty, is_opaque_name),
    }
}

/// Classifies `ty` by what it names, without resolving any name:
///
/// * A path whose last segment ends with `Result`, as [`is_result_path`] decides, is a `Result`.
/// * An `Option`, also behind references, is unknown, and so is a type that mentions anywhere an
///   `impl Trait`, a `_`, a type macro, a `Result` path, a qualified self type or a path whose
///   first segment `is_opaque_name` holds for, such as a type parameter or an alias.
/// * Any other type, such as `HookContext`, `Vec<u8>`, `()` or `&Ctx`, is no `Result`.
///
/// # Returns
///
/// What the type tells.
pub fn declared_type(
    ty: &syn::Type,
    is_opaque_name: &dyn Fn(&syn::Ident) -> bool,
) -> DeclaredReturn {
    let ty = peel_type_parens(ty);
    if let syn::Type::Path(type_path) = ty
        && type_path.qself.is_none()
        && is_result_path(&type_path.path)
    {
        return DeclaredReturn::Result;
    }
    let mut referenced = ty;
    while let syn::Type::Reference(type_reference) = referenced {
        referenced = peel_type_parens(&type_reference.elem);
    }
    if type_last_segment(referenced).is_some_and(|last| last == "Option") {
        return DeclaredReturn::Unknown;
    }
    let mut opaque_type_finder = OpaqueTypeFinder {
        is_opaque_name,
        is_found: false,
    };
    opaque_type_finder.visit_type(ty);
    if opaque_type_finder.is_found {
        DeclaredReturn::Unknown
    } else {
        DeclaredReturn::NotResult
    }
}

/// The `syn` visitor behind [`declared_type`], which finds whether a type mentions a part that may
/// hide a `Result`.
///
/// # Type Parameters
///
/// * `'opaque` - The lifetime of the predicate that tells the opaque names.
struct OpaqueTypeFinder<'opaque> {
    is_opaque_name: &'opaque dyn Fn(&syn::Ident) -> bool,
    is_found: bool,
}

impl<'ast> Visit<'ast> for OpaqueTypeFinder<'_> {
    fn visit_type_impl_trait(&mut self, _type_impl_trait: &'ast syn::TypeImplTrait) {
        self.is_found = true;
    }

    fn visit_type_infer(&mut self, _type_infer: &'ast syn::TypeInfer) {
        self.is_found = true;
    }

    fn visit_type_macro(&mut self, _type_macro: &'ast syn::TypeMacro) {
        self.is_found = true;
    }

    fn visit_type_path(&mut self, type_path: &'ast syn::TypePath) {
        let is_opaque_first = type_path
            .path
            .segments
            .first()
            .is_some_and(|segment| (self.is_opaque_name)(&segment.ident));
        if type_path.qself.is_some() || is_opaque_first {
            self.is_found = true;
        }
        syn::visit::visit_type_path(self, type_path);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if is_result_path(path) {
            self.is_found = true;
        }
        syn::visit::visit_path(self, path);
    }
}

/// # Returns
///
/// How a fn returning `ty` ends, as [`error_free_return`] decides it, or [`None`] if `ty` may carry
/// an error.
fn error_free_type(ty: &syn::Type) -> Option<ErrorFreeReturn> {
    match peel_type_parens(ty) {
        syn::Type::Tuple(type_tuple) if type_tuple.elems.is_empty() => {
            Some(ErrorFreeReturn::Nothing)
        }
        syn::Type::Never(_) => Some(ErrorFreeReturn::Never),
        ty => error_free_type(impl_future_output(ty)?),
    }
}

#[cfg(test)]
mod tests {
    use quote::ToTokens;

    use super::*;

    fn future_output_of(text: &str) -> Option<String> {
        let ty: syn::Type = syn::parse_str(text).expect("valid type");
        impl_future_output(&ty).map(|output| output.to_token_stream().to_string())
    }

    #[test]
    fn impl_future_outputs_are_found_in_any_bound() {
        assert_eq!(
            future_output_of("impl Future<Output = (A, B)> + Send"),
            Some("(A , B)".to_owned())
        );
        assert_eq!(
            future_output_of("(impl Send + std::future::Future<Output = u8>)"),
            Some("u8".to_owned())
        );
        assert_eq!(future_output_of("impl Iterator<Item = (A, B)>"), None);
        assert_eq!(future_output_of("Pin<Box<dyn Future<Output = u8>>>"), None);
        assert_eq!(future_output_of("u8"), None);
    }

    #[test]
    fn declared_types_are_classified_by_what_they_name() {
        let is_opaque_name = |ident: &syn::Ident| ident == "T" || ident == "Outcome";
        for (text, expected) in [
            ("Result<(), Error>", DeclaredReturn::Result),
            ("io::Result<()>", DeclaredReturn::Result),
            ("(DbResult<T>)", DeclaredReturn::Result),
            ("()", DeclaredReturn::NotResult),
            ("HookContext", DeclaredReturn::NotResult),
            ("Vec<u8>", DeclaredReturn::NotResult),
            ("Vec<Option<u8>>", DeclaredReturn::NotResult),
            ("&Ctx", DeclaredReturn::NotResult),
            ("!", DeclaredReturn::NotResult),
            ("Self", DeclaredReturn::NotResult),
            ("Box<dyn Error>", DeclaredReturn::NotResult),
            ("fn(u8) -> Ctx", DeclaredReturn::NotResult),
            ("Option<HookContext>", DeclaredReturn::Unknown),
            ("&Option<HookContext>", DeclaredReturn::Unknown),
            ("impl Display", DeclaredReturn::Unknown),
            ("T", DeclaredReturn::Unknown),
            ("Vec<T>", DeclaredReturn::Unknown),
            ("T::Item", DeclaredReturn::Unknown),
            ("<Load as Tr>::Out", DeclaredReturn::Unknown),
            ("BoxFuture<'_, Result<u8, Error>>", DeclaredReturn::Unknown),
            (
                "Pin<Box<dyn Future<Output = Result<u8, Error>>>>",
                DeclaredReturn::Unknown,
            ),
            ("(Ctx, Result<u8, Error>)", DeclaredReturn::Unknown),
            ("_", DeclaredReturn::Unknown),
            ("Outcome", DeclaredReturn::Unknown),
            ("ty!(u8)", DeclaredReturn::Unknown),
        ] {
            let ty: syn::Type = syn::parse_str(text).expect("valid type");
            assert_eq!(declared_type(&ty, &is_opaque_name), expected, "{text}");
        }
    }

    #[test]
    fn error_free_returns_are_told_by_syntax_alone() {
        for (text, expected) in [
            ("", Some(ErrorFreeReturn::Nothing)),
            ("-> ()", Some(ErrorFreeReturn::Nothing)),
            ("-> (())", Some(ErrorFreeReturn::Nothing)),
            ("-> !", Some(ErrorFreeReturn::Never)),
            (
                "-> impl Future<Output = ()> + Send",
                Some(ErrorFreeReturn::Nothing),
            ),
            (
                "-> impl Send + std::future::Future<Output = ()>",
                Some(ErrorFreeReturn::Nothing),
            ),
            ("-> impl Future<Output = !>", Some(ErrorFreeReturn::Never)),
            (
                "-> impl Future<Output = impl Future<Output = ()>>",
                Some(ErrorFreeReturn::Nothing),
            ),
            ("-> Result<(), Error>", None),
            ("-> Option<u8>", None),
            ("-> Unit", None),
            ("-> Poll<Result<(), Error>>", None),
            ("-> Pin<Box<dyn Future<Output = ()>>>", None),
            ("-> impl Future", None),
            ("-> impl Future<Output = Option<u8>>", None),
            ("-> (u8,)", None),
            ("-> u8", None),
        ] {
            let output: syn::ReturnType = syn::parse_str(text).expect("valid return type");
            assert_eq!(error_free_return(&output), expected, "{text}");
        }
    }

    #[test]
    fn missing_return_types_are_no_result() {
        let output: syn::ReturnType = syn::parse_str("").expect("valid return type");
        assert_eq!(
            declared_return(&output, &|_| false),
            DeclaredReturn::NotResult
        );
    }

    #[test]
    fn result_paths_end_with_result() {
        for (text, expected) in [
            ("Result", true),
            ("anyhow::Result", true),
            ("DbResult", true),
            ("Option", false),
            ("ResultSet", false),
        ] {
            let path: syn::Path = syn::parse_str(text).expect("valid path");
            assert_eq!(is_result_path(&path), expected, "{text}");
        }
    }
}
