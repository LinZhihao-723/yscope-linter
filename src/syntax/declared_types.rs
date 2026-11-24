//! Collecting the names of the types that a file, or every file of a package, declares.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use syn::visit::Visit;

use crate::source;

/// The names of the types that a syntax tree declares, at any depth.
#[derive(Debug, Default)]
pub struct TypeDeclarations {
    /// The names of the structs, enums and unions.
    pub value_type_names: HashSet<String>,

    /// The names of the type aliases.
    pub alias_names: HashSet<String>,
}

impl TypeDeclarations {
    /// # Returns
    ///
    /// The type declarations of `syntax_tree`.
    pub fn collect(syntax_tree: &syn::File) -> Self {
        let mut type_declaration_walker = TypeDeclarationWalker {
            type_declarations: Self::default(),
        };
        type_declaration_walker.visit_file(syntax_tree);
        type_declaration_walker.type_declarations
    }
}

/// Decides, with caching across a run, which names ending with `Result` a package declares as
/// structs, enums or unions.
#[derive(Debug, Default)]
pub struct PackageTypeCache {
    packages: RefCell<CachedPackages>,
}

impl PackageTypeCache {
    /// Decides whether the package of the file at `path` declares `result_name`, a name ending with
    /// `Result`, as a struct, enum or union, and never as a type alias.
    ///
    /// The package is the nearest directory above `path` with a `Cargo.toml`. It is read once per
    /// run: every `.rs` file under its directory, other than the files in `target` directories,
    /// hidden directories and nested packages. A package whose directory can't be walked, and a
    /// file that can't be read or parsed, declare nothing.
    ///
    /// # Returns
    ///
    /// Whether the package declares `result_name` as a struct, enum or union, or `false` if `path`
    /// isn't in a package.
    pub fn declares_value_type(&self, path: &Path, result_name: &str) -> bool {
        self.packages
            .borrow_mut()
            .declares_value_type(path, result_name)
    }
}

/// The packages that a [`PackageTypeCache`] has read.
#[derive(Debug, Default)]
struct CachedPackages {
    /// The package directory of each file looked up, or [`None`] for a file outside any package.
    package_directories: HashMap<PathBuf, Option<PathBuf>>,

    /// The names ending with `Result` that each package declares as structs, enums or unions and
    /// never as type aliases, by package directory.
    value_type_names: HashMap<PathBuf, HashSet<String>>,
}

impl CachedPackages {
    /// Decides what [`PackageTypeCache::declares_value_type`] describes, caching the package of
    /// `path` and the names it declares.
    ///
    /// # Returns
    ///
    /// Whether the package of `path` declares `result_name` as a struct, enum or union.
    fn declares_value_type(&mut self, path: &Path, result_name: &str) -> bool {
        let package_directory = self
            .package_directories
            .entry(path.to_path_buf())
            .or_insert_with(|| find_package_directory(path));
        let Some(package_directory) = package_directory else {
            return false;
        };
        self.value_type_names
            .entry(package_directory.clone())
            .or_insert_with_key(|package_directory| read_value_type_names(package_directory))
            .contains(result_name)
    }
}

/// The `syn` visitor that collects a [`TypeDeclarations`].
struct TypeDeclarationWalker {
    type_declarations: TypeDeclarations,
}

impl<'ast> Visit<'ast> for TypeDeclarationWalker {
    fn visit_item_struct(&mut self, item_struct: &'ast syn::ItemStruct) {
        self.type_declarations
            .value_type_names
            .insert(item_struct.ident.to_string());
        syn::visit::visit_item_struct(self, item_struct);
    }

    fn visit_item_enum(&mut self, item_enum: &'ast syn::ItemEnum) {
        self.type_declarations
            .value_type_names
            .insert(item_enum.ident.to_string());
        syn::visit::visit_item_enum(self, item_enum);
    }

    fn visit_item_union(&mut self, item_union: &'ast syn::ItemUnion) {
        self.type_declarations
            .value_type_names
            .insert(item_union.ident.to_string());
        syn::visit::visit_item_union(self, item_union);
    }

    fn visit_item_type(&mut self, item_type: &'ast syn::ItemType) {
        self.type_declarations
            .alias_names
            .insert(item_type.ident.to_string());
        syn::visit::visit_item_type(self, item_type);
    }
}

/// # Returns
///
/// The nearest directory above `path` with a `Cargo.toml`, or [`None`] if `path` can't be resolved
/// or no such directory exists.
fn find_package_directory(path: &Path) -> Option<PathBuf> {
    let path = fs::canonicalize(path).ok()?;
    path.ancestors()
        .skip(1)
        .find(|directory| is_package_directory(directory))
        .map(Path::to_path_buf)
}

/// # Returns
///
/// The names ending with `Result` that the package at `package_directory` declares as structs,
/// enums or unions and never as type aliases, as [`PackageTypeCache::declares_value_type`] reads
/// the package.
fn read_value_type_names(package_directory: &Path) -> HashSet<String> {
    let mut files = Vec::new();
    if source::walk_directory(package_directory, &is_package_directory, &mut files).is_err() {
        return HashSet::new();
    }
    let mut package_declarations = TypeDeclarations::default();
    for file in files {
        let Ok(source_text) = fs::read_to_string(&file) else {
            continue;
        };
        if !may_declare_result_name(&source_text) {
            continue;
        }
        let Ok(syntax_tree) = syn::parse_file(&source_text) else {
            continue;
        };
        let file_declarations = TypeDeclarations::collect(&syntax_tree);
        package_declarations
            .value_type_names
            .extend(file_declarations.value_type_names);
        package_declarations
            .alias_names
            .extend(file_declarations.alias_names);
    }
    let TypeDeclarations {
        mut value_type_names,
        alias_names,
    } = package_declarations;
    value_type_names.retain(|name| name.ends_with("Result") && !alias_names.contains(name));
    value_type_names
}

/// # Returns
///
/// Whether `directory` has a `Cargo.toml`.
fn is_package_directory(directory: &Path) -> bool {
    directory.join("Cargo.toml").is_file()
}

/// # Returns
///
/// Whether `source_text` has a `struct`, `enum`, `union` or `type` word directly followed by a word
/// ending with `Result`, which every file that declares such a type has.
fn may_declare_result_name(source_text: &str) -> bool {
    let mut previous_word = "";
    for word in source_text
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .filter(|word| !word.is_empty())
    {
        if matches!(previous_word, "struct" | "enum" | "union" | "type") && word.ends_with("Result")
        {
            return true;
        }
        previous_word = word;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().expect("a file path has a parent"))
            .expect("failed to create the parent directory");
        fs::write(path, contents).expect("failed to write the test file");
    }

    fn test_directory(test_name: &str) -> PathBuf {
        let directory = std::env::temp_dir()
            .join(format!(
                "yscope-linter-declared-types-{}",
                std::process::id()
            ))
            .join(test_name);
        if directory.exists() {
            fs::remove_dir_all(&directory).expect("failed to clear the test directory");
        }
        directory
    }

    #[test]
    fn type_declarations_are_collected_at_any_depth() {
        let syntax_tree = syn::parse_file(
            "struct A;\nenum B {}\nmod inner { union C { bits: u8 } type D = u8; }\nfn f() { \
             struct E; }\ntrait T { type F; }",
        )
        .expect("valid file");
        let type_declarations = TypeDeclarations::collect(&syntax_tree);
        let mut value_type_names: Vec<_> = type_declarations.value_type_names.into_iter().collect();
        value_type_names.sort();
        assert_eq!(value_type_names, ["A", "B", "C", "E"]);
        assert_eq!(
            type_declarations.alias_names,
            HashSet::from(["D".to_owned()])
        );
    }

    #[test]
    fn packages_declare_the_result_named_value_types_of_their_files() {
        let directory = test_directory("packages");
        let package = directory.join("package");
        write_file(&package.join("Cargo.toml"), "");
        write_file(&package.join("src/lib.rs"), "mod infra;\n");
        write_file(
            &package.join("tests/infra.rs"),
            "pub struct WorkloadResult;\npub enum ProbeResult {}\nstruct Plain;\npub struct \
             AliasedResult;\n",
        );
        write_file(
            &package.join("src/alias.rs"),
            "pub type AliasedResult<T> = Result<T, Error>;\n",
        );
        write_file(&package.join("src/broken.rs"), "struct BrokenResult\n");
        write_file(&package.join("target/build.rs"), "struct TargetResult;\n");
        write_file(&package.join(".hidden/a.rs"), "struct HiddenResult;\n");
        write_file(&package.join("nested/Cargo.toml"), "");
        write_file(&package.join("nested/src/lib.rs"), "struct NestedResult;\n");
        write_file(&directory.join("outside.rs"), "struct OutsideResult;\n");

        let package_type_cache = PackageTypeCache::default();
        let subject = package.join("src/lib.rs");
        let declared: Vec<_> = [
            "WorkloadResult",
            "ProbeResult",
            "Plain",
            "AliasedResult",
            "BrokenResult",
            "TargetResult",
            "HiddenResult",
            "NestedResult",
            "OutsideResult",
        ]
        .into_iter()
        .map(|name| package_type_cache.declares_value_type(&subject, name))
        .collect();
        assert_eq!(
            declared,
            [true, true, false, false, false, false, false, false, false]
        );
        assert!(
            package_type_cache
                .declares_value_type(&package.join("tests/infra.rs"), "WorkloadResult")
        );
        assert!(
            !package_type_cache
                .declares_value_type(&package.join("nested/src/lib.rs"), "WorkloadResult")
        );
        assert!(
            !package_type_cache.declares_value_type(&directory.join("outside.rs"), "OutsideResult")
        );
    }

    #[test]
    fn result_names_are_found_after_a_declaring_keyword() {
        let cases = [
            ("pub struct WorkloadResult {", true),
            ("enum ProbeResult<T>", true),
            ("union RawResult", true),
            ("pub(crate) type DbResult<T> = Result<T, E>;", true),
            ("fn f() -> WorkloadResult", false),
            ("struct Workload;\nlet result = WorkloadResult;", false),
            ("struct ResultSet", false),
        ];
        for (source_text, expected) in cases {
            assert_eq!(
                may_declare_result_name(source_text),
                expected,
                "{source_text:?}"
            );
        }
    }
}
