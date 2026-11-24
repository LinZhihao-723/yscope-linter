//! Classifying what a fn signature returns: nothing, a `Result`, or another value.

use crate::syntax::types::peel_type_parens;

/// What a fn returns, as its signature spells it.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the signature is in.
pub enum ReturnKind<'ast> {
    /// No return type, `()` or `!`, or an `impl Future` whose `Output` is one of them.
    Unit,

    /// A `Result` path, or an `impl Future` whose `Output` is one.
    Result(ResultReturn<'ast>),

    /// Any other type.
    Value,
}

impl<'ast> ReturnKind<'ast> {
    /// Classifies `output`:
    ///
    /// * An omitted return type, `()` and `!` are unit.
    /// * A path whose last segment ends with `Result`, such as `Result`, `anyhow::Result` or
    ///   `DbResult`, is a `Result`.
    /// * An `impl` type with a `Future<Output = R>` bound is classified by `R`, where an `impl`
    ///   type in `R` is a value.
    /// * Any other type is a value.
    ///
    /// # Returns
    ///
    /// The classified return.
    pub fn of(output: &'ast syn::ReturnType) -> Self {
        let syn::ReturnType::Type(_, return_type) = output else {
            return Self::Unit;
        };
        if let syn::Type::ImplTrait(type_impl_trait) = peel_type_parens(return_type)
            && let Some(output_type) = type_impl_trait.bounds.iter().find_map(future_output)
        {
            return Self::of_type(output_type, true);
        }
        Self::of_type(return_type, false)
    }

    /// Classifies `ty` as [`Self::of`] does, but without looking into an `impl Future`.
    ///
    /// # Returns
    ///
    /// The classified type, where `is_future_output` tells whether it is the `Output` of an
    /// `impl Future`.
    fn of_type(ty: &'ast syn::Type, is_future_output: bool) -> Self {
        if is_unit_type(ty) {
            return Self::Unit;
        }
        match peel_type_parens(ty) {
            syn::Type::Path(type_path) if is_result_path(&type_path.path) => {
                Self::Result(ResultReturn {
                    path: &type_path.path,
                    is_future_output,
                    ok_type: OkType::of(&type_path.path),
                })
            }
            _ => Self::Value,
        }
    }
}

/// A returned `Result` path.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the signature is in.
pub struct ResultReturn<'ast> {
    pub path: &'ast syn::Path,

    /// Whether the path is the `Output` of an `impl Future` return type.
    pub is_future_output: bool,

    pub ok_type: OkType,
}

/// What the `Ok` type of a `Result` path is.
#[derive(Debug, PartialEq, Eq)]
pub enum OkType {
    /// `()` or `!`.
    Unit,

    /// Any other type.
    Value,

    /// The path has no generic type arguments, such as an alias like `DbResult`, so its `Ok` type
    /// isn't spelled.
    Unknown,
}

impl OkType {
    /// # Returns
    ///
    /// The `Ok` type of `result_path`, the first generic type argument of its last segment.
    fn of(result_path: &syn::Path) -> Self {
        let Some(last_segment) = result_path.segments.last() else {
            return Self::Unknown;
        };
        let syn::PathArguments::AngleBracketed(arguments) = &last_segment.arguments else {
            return Self::Unknown;
        };
        let ok_type = arguments.args.iter().find_map(|argument| match argument {
            syn::GenericArgument::Type(argument_type) => Some(argument_type),
            _ => None,
        });
        match ok_type {
            Some(ok_type) if is_unit_type(ok_type) => Self::Unit,
            Some(_) => Self::Value,
            None => Self::Unknown,
        }
    }
}

/// # Returns
///
/// Whether `ty` is `()` or `!`.
fn is_unit_type(ty: &syn::Type) -> bool {
    match peel_type_parens(ty) {
        syn::Type::Tuple(type_tuple) => type_tuple.elems.is_empty(),
        syn::Type::Never(_) => true,
        _ => false,
    }
}

/// # Returns
///
/// Whether `path`'s last segment ends with `Result`.
fn is_result_path(path: &syn::Path) -> bool {
    path.segments
        .last()
        .is_some_and(|segment| segment.ident.to_string().ends_with("Result"))
}

/// # Returns
///
/// The `Output` of `bound` if it is a `Future<Output = ..>` bound, or [`None`] otherwise.
fn future_output(bound: &syn::TypeParamBound) -> Option<&syn::Type> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`ReturnKind`] without its borrowed path.
    #[derive(Debug, PartialEq, Eq)]
    enum Shape {
        Unit,
        Result {
            ok_type: OkType,
            is_future_output: bool,
        },
        Value,
    }

    fn shape(return_type: &str) -> Shape {
        let item_fn: syn::ItemFn =
            syn::parse_str(&format!("fn f() {return_type} {{}}")).expect("valid fn");
        match ReturnKind::of(&item_fn.sig.output) {
            ReturnKind::Unit => Shape::Unit,
            ReturnKind::Result(result_return) => Shape::Result {
                ok_type: result_return.ok_type,
                is_future_output: result_return.is_future_output,
            },
            ReturnKind::Value => Shape::Value,
        }
    }

    #[test]
    fn return_types_are_classified() {
        let result = |ok_type: OkType| Shape::Result {
            ok_type,
            is_future_output: false,
        };
        let future_result = |ok_type: OkType| Shape::Result {
            ok_type,
            is_future_output: true,
        };
        let cases = [
            ("", Shape::Unit),
            ("-> ()", Shape::Unit),
            ("-> (())", Shape::Unit),
            ("-> !", Shape::Unit),
            ("-> Self", Shape::Value),
            ("-> Option<T>", Shape::Value),
            ("-> (u8, u8)", Shape::Value),
            ("-> &str", Shape::Value),
            ("-> impl Iterator<Item = u8>", Shape::Value),
            (
                "-> Pin<Box<dyn Future<Output = Result<u8, E>>>>",
                Shape::Value,
            ),
            ("-> Poll<Result<u8, E>>", Shape::Value),
            ("-> Fallible<u8>", Shape::Value),
            ("-> Result<T>", result(OkType::Value)),
            ("-> Result<u8, E>", result(OkType::Value)),
            ("-> Result<(), E>", result(OkType::Unit)),
            ("-> Result<()>", result(OkType::Unit)),
            ("-> Result<!, E>", result(OkType::Unit)),
            ("-> anyhow::Result<()>", result(OkType::Unit)),
            ("-> io::Result<usize>", result(OkType::Value)),
            ("-> Result<'a, (), E>", result(OkType::Unit)),
            ("-> DbResult", result(OkType::Unknown)),
            ("-> <T as Trait>::Result", result(OkType::Unknown)),
            (
                "-> impl Future<Output = Result<u8, E>> + Send",
                future_result(OkType::Value),
            ),
            (
                "-> impl Send + Future<Output = io::Result<()>>",
                future_result(OkType::Unit),
            ),
            ("-> impl Future<Output = ()>", Shape::Unit),
            ("-> impl Future<Output = u8>", Shape::Value),
            ("-> impl Future", Shape::Value),
            ("-> impl Add<Output = Result<u8, E>>", Shape::Value),
            (
                "-> impl Future<Output = impl Future<Output = Result<u8, E>>>",
                Shape::Value,
            ),
        ];
        for (return_type, expected) in cases {
            assert_eq!(shape(return_type), expected, "{return_type:?}");
        }
    }
}
