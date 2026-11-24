//! Classifying what a fn signature returns: nothing, a `Result`, or another value.

use std::collections::HashSet;
use std::path::Path;

use crate::syntax::crate_names::CrateNames;
use crate::syntax::declared_types::PackageTypeCache;
use crate::syntax::declared_types::TypeDeclarations;
use crate::syntax::types::peel_type_parens;

/// Classifies the returns of the fns in one file.
///
/// # Type Parameters
///
/// * `'context` - The lifetime of the file's path and of the run's package type cache.
pub struct ReturnClassifier<'context> {
    /// The names of the structs, enums and unions the file declares, at any depth.
    declared_type_names: HashSet<String>,

    crate_names: CrateNames,
    path: &'context Path,
    package_type_cache: &'context PackageTypeCache,
}

impl<'context> ReturnClassifier<'context> {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// A classifier of the fn returns in `syntax_tree`, the tree of the file at `path`, which looks
    /// up the types of the file's package in `package_type_cache`.
    pub fn new(
        syntax_tree: &syn::File,
        path: &'context Path,
        package_type_cache: &'context PackageTypeCache,
    ) -> Self {
        Self {
            declared_type_names: TypeDeclarations::collect(syntax_tree).value_type_names,
            crate_names: CrateNames::collect(syntax_tree),
            path,
            package_type_cache,
        }
    }

    /// Classifies `output`:
    ///
    /// * An omitted return type, `()` and `!` are unit.
    /// * An associated type, such as `Self::ReadyResult` or `<T as Trait>::Result`, is a value.
    /// * A path whose last segment the file declares as a struct, enum or union is a value.
    /// * A path that names an item of the crate, as [`CrateNames::is_crate_path`] decides, or a
    ///   one-segment path in a file with a crate-local glob import, is a value if its last segment
    ///   is a struct, enum or union of the file's package, as
    ///   [`PackageTypeCache::declares_value_type`] decides.
    /// * Any other path whose last segment ends with `Result`, such as `Result`, `anyhow::Result`
    ///   or `DbResult`, is a `Result`.
    /// * An `impl` type with a `Future<Output = R>` bound is classified by `R`, where an `impl`
    ///   type in `R` is a value.
    /// * Any other type is a value.
    ///
    /// # Type Parameters
    ///
    /// * `'ast` - The lifetime of the syntax tree `output` is in.
    ///
    /// # Returns
    ///
    /// The classified return.
    pub fn classify<'ast>(&self, output: &'ast syn::ReturnType) -> ReturnKind<'ast> {
        let syn::ReturnType::Type(_, return_type) = output else {
            return ReturnKind::Unit;
        };
        if let syn::Type::ImplTrait(type_impl_trait) = peel_type_parens(return_type)
            && let Some(output_type) = type_impl_trait.bounds.iter().find_map(future_output)
        {
            return self.classify_type(output_type, true);
        }
        self.classify_type(return_type, false)
    }

    /// Classifies `ty` as [`Self::classify`] does, but without looking into an `impl Future`.
    ///
    /// # Type Parameters
    ///
    /// * `'ast` - The lifetime of the syntax tree `ty` is in.
    ///
    /// # Returns
    ///
    /// The classified type, where `is_future_output` tells whether it is the `Output` of an
    /// `impl Future`.
    fn classify_type<'ast>(&self, ty: &'ast syn::Type, is_future_output: bool) -> ReturnKind<'ast> {
        if is_unit_type(ty) {
            return ReturnKind::Unit;
        }
        match peel_type_parens(ty) {
            syn::Type::Path(type_path) if self.is_result_path(type_path) => {
                ReturnKind::Result(ResultReturn {
                    path: &type_path.path,
                    is_future_output,
                    ok_type: OkType::of(&type_path.path),
                })
            }
            _ => ReturnKind::Value,
        }
    }

    /// # Returns
    ///
    /// Whether `type_path` names a `Result`: its last segment ends with `Result`, it isn't an
    /// associated type, and neither the file nor, for a crate-local path, the file's package
    /// declares its last segment as a struct, enum or union.
    fn is_result_path(&self, type_path: &syn::TypePath) -> bool {
        let segments = &type_path.path.segments;
        let is_associated_type = type_path.qself.is_some()
            || (segments.len() > 1
                && segments
                    .first()
                    .is_some_and(|segment| segment.ident == "Self"));
        if is_associated_type {
            return false;
        }
        let Some(last_segment) = segments.last() else {
            return false;
        };
        let name = last_segment.ident.to_string();
        if !name.ends_with("Result") || self.declared_type_names.contains(&name) {
            return false;
        }
        let is_crate_path = self.crate_names.is_crate_path(&type_path.path)
            || (segments.len() == 1 && self.crate_names.has_crate_glob_import());
        !(is_crate_path
            && self
                .package_type_cache
                .declares_value_type(self.path, &name))
    }
}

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
    use std::fs;
    use std::path::PathBuf;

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

    /// # Returns
    ///
    /// The shape of `return_type` in a file that has `declarations` before the fn and that no
    /// package holds.
    ///
    /// # Panics
    ///
    /// Panics if the file doesn't parse.
    fn shape(declarations: &str, return_type: &str) -> Shape {
        shape_at(
            Path::new("nonexistent-fixture-directory/subject.rs"),
            &PackageTypeCache::default(),
            declarations,
            return_type,
        )
    }

    /// # Returns
    ///
    /// The shape of `return_type` in the file at `path` if the file has `declarations` before the
    /// fn, with the package types of `package_type_cache`.
    ///
    /// # Panics
    ///
    /// Panics if the file doesn't parse.
    fn shape_at(
        path: &Path,
        package_type_cache: &PackageTypeCache,
        declarations: &str,
        return_type: &str,
    ) -> Shape {
        let syntax_tree = syn::parse_file(&format!("{declarations}\nfn f() {return_type} {{}}"))
            .expect("valid file");
        let Some(syn::Item::Fn(item_fn)) = syntax_tree.items.last() else {
            panic!("the file should end with the fn");
        };
        let return_classifier = ReturnClassifier::new(&syntax_tree, path, package_type_cache);
        match return_classifier.classify(&item_fn.sig.output) {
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
            ("-> self::DbResult<u8>", result(OkType::Value)),
            ("-> Self::ReadyResult", Shape::Value),
            ("-> <T as Trait>::Result", Shape::Value),
            ("-> <Self as Trait>::Result<u8>", Shape::Value),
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
            (
                "-> impl Future<Output = Self::FinalizationResult>",
                Shape::Value,
            ),
        ];
        for (return_type, expected) in cases {
            assert_eq!(shape("", return_type), expected, "{return_type:?}");
        }
    }

    #[test]
    fn result_names_declared_as_structs_enums_or_unions_are_values() {
        let declarations = "struct WorkloadResult { count: usize }\nenum ProbeResult { Up, Down \
                            }\nmod inner { pub union RawResult { bits: u8 } }\nfn helper() { \
                            struct LocalResult; }\ntype DbResult = Result<(), DbError>;";
        let cases = [
            ("-> WorkloadResult", Shape::Value),
            ("-> crate::ProbeResult", Shape::Value),
            ("-> inner::RawResult", Shape::Value),
            ("-> LocalResult", Shape::Value),
            ("-> impl Future<Output = WorkloadResult>", Shape::Value),
            (
                "-> DbResult",
                Shape::Result {
                    ok_type: OkType::Unknown,
                    is_future_output: false,
                },
            ),
            (
                "-> Result<WorkloadResult, E>",
                Shape::Result {
                    ok_type: OkType::Value,
                    is_future_output: false,
                },
            ),
        ];
        for (return_type, expected) in cases {
            assert_eq!(
                shape(declarations, return_type),
                expected,
                "{return_type:?}"
            );
        }
    }

    #[test]
    fn crate_local_result_names_that_the_package_declares_as_values_are_values() {
        let package = std::env::temp_dir()
            .join(format!("yscope-linter-return-type-{}", std::process::id()))
            .join("package");
        if package.exists() {
            fs::remove_dir_all(&package).expect("failed to clear the test directory");
        }
        let write_file = |relative_path: &str, contents: &str| {
            let path: PathBuf = package.join(relative_path);
            fs::create_dir_all(path.parent().expect("a file path has a parent"))
                .expect("failed to create the parent directory");
            fs::write(&path, contents).expect("failed to write the test file");
            path
        };
        write_file("Cargo.toml", "");
        write_file(
            "tests/infra.rs",
            "pub struct WorkloadResult;\npub struct ExternalResult;\npub type DbResult<T> = \
             Result<T, DbError>;\n",
        );
        let subject = write_file("tests/subject.rs", "");
        let package_type_cache = PackageTypeCache::default();
        let unknown_result = || Shape::Result {
            ok_type: OkType::Unknown,
            is_future_output: false,
        };
        let cases = [
            (
                "use super::infra::WorkloadResult;",
                "-> WorkloadResult",
                Shape::Value,
            ),
            (
                "use super::infra::WorkloadResult;",
                "-> impl Future<Output = WorkloadResult>",
                Shape::Value,
            ),
            ("", "-> crate::infra::WorkloadResult", Shape::Value),
            ("mod infra;", "-> infra::WorkloadResult", Shape::Value),
            ("use super::*;", "-> WorkloadResult", Shape::Value),
            ("", "-> WorkloadResult", unknown_result()),
            ("", "-> other::WorkloadResult", unknown_result()),
            (
                "use other::ExternalResult;",
                "-> ExternalResult",
                unknown_result(),
            ),
            (
                "use super::infra::UndeclaredResult;",
                "-> UndeclaredResult",
                unknown_result(),
            ),
            (
                "use super::infra::DbResult;",
                "-> DbResult<u8>",
                Shape::Result {
                    ok_type: OkType::Value,
                    is_future_output: false,
                },
            ),
        ];
        for (declarations, return_type, expected) in cases {
            assert_eq!(
                shape_at(&subject, &package_type_cache, declarations, return_type),
                expected,
                "{declarations:?} {return_type:?}"
            );
        }
    }
}
