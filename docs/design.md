# yscope-linter design

This document is for maintainers. It describes how `yscope-linter` is built: its pipeline, its
modules, and the models behind its rules. What the tool checks and how to use it are documented for
users elsewhere:

* [`README.md`](../README.md): installation, the command line, output and exit codes, the cargo
  integration and its settings, and CI use.
* [`docs/rules/README.md`](rules/README.md): the rule index, with the codes, the naming standard and
  the deprecation policy.
* [`docs/rules/comment-greedy-wrap.md`](rules/comment-greedy-wrap.md): the comment rule, with its
  exemptions.
* [`docs/rules/errors-doc.md`](rules/errors-doc.md): the `# Errors` rule, with the accepted
  documentation format and its findings.
* [`docs/rules/errors-doc-opaque.md`](rules/errors-doc-opaque.md): the rule for the error sites that
  `errors-doc` can't attribute, with their statement-level confirmations.
* [`docs/rules/symbol-order.md`](rules/symbol-order.md): the item ordering rule.
* [`docs/rules/type-params-doc.md`](rules/type-params-doc.md): the `# Type Parameters` rule.
* [`docs/rules/trait-params-doc.md`](rules/trait-params-doc.md): the `# Parameters` rule.
* [`docs/rules/tuple-returns-doc.md`](rules/tuple-returns-doc.md): the rule for the `# Returns`
  sections of fns that return tuples.
* [`docs/suppression.md`](suppression.md): the suppression comments.

This document doesn't repeat those. It links to them where the user-facing behavior is the
specification.

## Contents

* [Scope](#scope)
* [Architecture](#architecture)
  * [Module layout](#module-layout)
  * [Code conventions](#code-conventions)
  * [Dependencies](#dependencies)
* [Pipeline](#pipeline)
* [Cargo mode](#cargo-mode)
  * [Workspace discovery](#workspace-discovery)
  * [Package files](#package-files)
  * [Settings](#settings)
* [FileContext](#filecontext)
* [Rule registry](#rule-registry)
  * [Codes and selectors](#codes-and-selectors)
  * [Adding a rule](#adding-a-rule)
  * [Deprecating a rule](#deprecating-a-rule)
* [Comment lexer](#comment-lexer)
* [Markdown classifier](#markdown-classifier)
  * [Block starts](#block-starts)
* [comment-greedy-wrap](#comment-greedy-wrap)
  * [Fit test](#fit-test)
  * [rustfmt hint](#rustfmt-hint)
  * [Blocks](#blocks)
  * [Line kinds](#line-kinds)
  * [Paragraph machine](#paragraph-machine)
  * [Design notes](#design-notes)
* [errors-doc](#errors-doc)
  * [Stages](#stages)
  * [Item walk](#item-walk)
  * [Out-of-line test modules](#out-of-line-test-modules)
  * [Doc lines](#doc-lines)
  * [Parsing the `# Errors` section](#parsing-the--errors-section)
  * [Symbol paths and matching](#symbol-paths-and-matching)
  * [File index](#file-index)
  * [Body scan](#body-scan)
  * [Comparison](#comparison)
* [errors-doc-opaque](#errors-doc-opaque)
* [Parameter sections](#parameter-sections)
* [symbol-order](#symbol-order)
  * [Checked scopes](#checked-scopes)
  * [Sort keys](#sort-keys)
  * [Minimal moves](#minimal-moves)
  * [symbol-order diagnostics](#symbol-order-diagnostics)
* [type-params-doc](#type-params-doc)
* [trait-params-doc](#trait-params-doc)
* [tuple-returns-doc](#tuple-returns-doc)
* [Suppression internals](#suppression-internals)
* [Diagnostics and output](#diagnostics-and-output)
* [Line ranges and the diff filter](#line-ranges-and-the-diff-filter)
* [Testing](#testing)
* [Known limits](#known-limits)
* [Rejected alternatives](#rejected-alternatives)
* [Open questions](#open-questions)

## Scope

The tool enforces y-scope Rust style rules that neither rustfmt nor clippy can check. It was built
against two code bases, [y-scope/clp](https://github.com/y-scope/clp) and
[y-scope/spider](https://github.com/y-scope/spider), and the motivating examples below come from
them.

Goals:

* No false positives on those code bases beyond a short, reviewed list, each of which is either a
  real violation or suppressed with a reason.
* Catch the real misses: under-filled comment lines, missing call bullets, missing direct
  bullets, and stale bullets left behind by a refactor.
* Be cheap enough to run in CI on the changed lines only, including the lines a change deleted.

Non-goals:

* Requiring a `# Errors` section. Only existing sections are checked; `clippy::missing_errors_doc`
  covers their presence.
* Requiring a `# Returns` section in `tuple-returns-doc`. It checks only the sections that exist;
  requiring them is the scope of a separate rule,
  [y-scope/yscope-linter#7](https://github.com/y-scope/yscope-linter/issues/7).
* Requiring docstrings. Every docstring rule skips an item without one: `missing_docs` and review
  cover their presence. `type-params-doc` and `trait-params-doc` do require their section in a
  docstring that exists.
* Type resolution. The tool works on syntax only and never runs rustc or rust-analyzer.
* Cross-file resolution, except the parent-file lookup for [out-of-line test
  modules](#out-of-line-test-modules).
* Auto-fixing. Messages say what to write, but the tool never rewrites files.

## Architecture

The package is a library with two thin binaries, edition 2024. The library holds the whole tool, and
its only public items are the two entry points, `main` and `cargo_main`. The `yscope-linter` binary
calls `main`, and the `cargo-yscope-linter` binary, which cargo runs for `cargo yscope-linter`,
calls `cargo_main`. Integration tests drive the built binaries, so nothing else needs a public
library surface.

### Module layout

Entry and configuration:

* `src/lib.rs`: module declarations, the two entry points, printing, and the exit-code mapping.
* `src/main.rs` and `src/bin/cargo-yscope-linter.rs`: the binaries, each one call to an entry point.
* `src/cli.rs`: the `clap` derive types of both command lines, which share `LintOptions`, and their
  conversion into a validated `LintConfig` or `CargoConfig`.
* `src/config.rs`: `LintConfig`, with the `CheckConfig`, the targets, the diff input, the excludes
  and the `OutputFormat`; `CargoConfig`, with the manifest path, the `PackageSelection`, the
  command-line `Settings`, the diff input and the `OutputFormat`; and `CheckConfig`, the enabled
  `RuleSet`, the `Width` and the `RuleSet` of the rules that skip test code, which the rules check a
  file with.
* `src/error.rs`: the fatal `Error` enum (I/O, invalid arguments, invalid diff, cargo failures,
  invalid settings, unknown packages), with a hand-written `Display` and `Error`.

Input selection:

* `src/source.rs`: target parsing, the directory walk, excludes, the `@generated` check, and the
  per-file `LineFilter`.
* `src/line_ranges.rs`: `LineSpan` and `LineRanges`, with parsing, union and intersection.
* `src/diff.rs`: a unified diff to per-file `LineRanges`.
* `src/cargo/`: the [cargo mode](#cargo-mode). `metadata.rs` runs `cargo metadata` and selects the
  packages, `settings.rs` parses and merges the `Settings`, and `plan.rs` builds the `Plan`: the
  files of each selected package, with its settings.

Per-file core:

* `src/driver.rs`: the run, and the per-file pipeline in `FileChecker`.
* `src/file_context.rs`: [`FileContext`](#filecontext), the per-file input of the rules.
* `src/lexer.rs`: the [comment lexer](#comment-lexer).
* `src/markdown/`: the [line-level Markdown classifier](#markdown-classifier) the comment and
  docstring rules share. `line.rs` recognizes indents, ATX headers, fences, list items and link
  reference definitions, `block_start.rs` classifies the block that a line opens, and `inline.rs`
  splits a paragraph into [inline tokens](#inline-tokens).
* `src/suppression.rs`: [suppression](#suppression-internals) parsing, coverage, and
  unused-suppression reporting.
* `src/diagnostic.rs`: diagnostic codes, positions, anchor spans, sorting and rendering.

Rule-agnostic helpers:

* `src/syntax/`: helpers over `syn` trees. `span.rs` converts span locations to positions,
  `item_lines.rs` finds the lines of every item or of one item or statement, `statement_lines.rs`
  finds the lines of every statement, `symbol_path.rs` normalizes paths, `types.rs` looks through
  parenthesized types and `impl Future` outputs and recognizes `Result` paths, `test_code.rs`
  recognizes test attributes and out-of-line test modules, `visibility.rs` classifies visibilities
  into the ordering groups, `crate_names.rs` tells crate-local paths from foreign ones,
  `doc_items.rs` walks the items whose docstrings document their signatures, and `expr_text.rs`
  renders short expressions for messages, with call arguments elided.
* `src/doc/`: helpers over docstrings. `doc_lines.rs` turns `#[doc]` attributes into positioned
  lines, `links.rs` finds code spans, links and link reference definitions, `section.rs` selects a
  `# Title` section and groups its lines, and `param_section.rs` parses and compares the sections
  that document parameters one bullet each.

Rules:

* `src/rules/registry.rs`: `RuleId` with each rule's name, code and deprecation state, `Code` and
  `CodeSet`, the `RuleSelector` that `--rule` and suppressions parse, and the `Rule` enum that
  dispatches a file to each enabled rule.
* `src/rules/greedy_wrap/`: `line_kind.rs` classifies lines, `paragraph.rs` splits blocks and runs
  the paragraph machine, `rustfmt_lists.rs` finds the lines that rustfmt wraps one column early, and
  `check.rs` holds the `Checker` with the fit test and the split-token check.
* `src/rules/errors_doc/`: `items.rs` (item walk), `errors_section.rs` (section parsing),
  `symbol.rs` (matching), `file_index.rs` (per-file index), `body.rs` (body scan), `pass_through.rs`
  (helper pass-through), `macros.rs` (macro handling), `known_apis.rs` (library API tables) and
  `check.rs` (the `Checker` and the comparison). `body`, `errors_section`, `file_index` and `items`
  are visible to the other rules, for `errors_doc_opaque`.
* `src/rules/errors_doc_opaque/`: `check.rs`, the [`errors-doc-opaque`](#errors-doc-opaque)
  `Checker`, which reuses the item walk, the section parser and the body scan of `errors_doc`.
* `src/rules/symbol_order/`: `scope.rs` (the counted items of a scope and their keys), `keys.rs`
  (sort keys and reasons), `moves.rs` (the kept subsequence and placements) and `check.rs` (the
  `Checker`, the scope walk and the diagnostics).
* `src/rules/type_params_doc/`, `src/rules/trait_params_doc/` and `src/rules/tuple_returns_doc/`:
  each a `check.rs` with the rule's `Checker`, plus whatever modules the rule needs.

Tests:

* `tests/cli.rs` and `tests/cargo.rs`: end-to-end tests of the two binaries, with the helpers they
  share in `tests/support/`.

### Code conventions

* `mod.rs` files are tables of contents: declarations and named re-exports only.
* Items inside private modules use plain `pub`. `clippy::nursery` is on, and its
  `redundant_pub_crate` lint rejects `pub(crate)` there. All modules stay private in `lib.rs`, so
  nothing but the entry points escapes the crate.
* Unit tests live next to the code, in `#[cfg(test)] mod tests`.
* There are no tuple structs, including newtypes. `Width` is `struct Width { columns: NonZeroUsize
  }`.
* The tool dogfoods itself: `yscope-linter src tests` must be clean.

### Dependencies

`Cargo.toml` names every dependency down to its patch version, and `Cargo.lock` is committed so that
`cargo install --locked` reproduces a release.

* `clap` with `derive`.
* `proc-macro2` with `span-locations`, so that `Span::start()` returns real lines and columns
  outside a proc macro.
* `quote`, for `ToTokens`, which turns an item back into the tokens whose spans give the lines of an
  `allow-item` item.
* `serde` with `derive`, and `serde_json`, to read the output of `cargo metadata` and the
  `metadata.yscope-linter` tables in it. `serde_derive` uses the same `syn` as the tool, so the two
  add only `serde_core`, `itoa`, `memchr` and `zmij` besides themselves.
* `syn` with `default-features = false` and `clone-impls`, `full`, `parsing`, `printing` and
  `visit`. The body scanner holds the future that a future wrapper wraps in a `Cow<syn::Expr>`,
  owned when it is parsed from the tokens of a `pin!(..)`, and `Cow` needs `Clone`. No other
  syntax is cloned.

There is no `regex`, `walkdir`, `thiserror`, `anyhow`, `cargo_metadata` or `toml`. The error enum is
small enough to write by hand, and `std::fs::read_dir` is enough for the walk. `cargo_metadata`
would add `camino`, `cargo-platform`, `semver` and `thiserror` to model fields the tool never reads,
and the settings would still need `serde`. `cargo metadata` already turns the `metadata` tables of
every `Cargo.toml` into JSON, so no TOML parser is needed either.

Adding `serde_json` made `assert_eq!(vec, [])` ambiguous in tests, since it implements
`PartialEq<Value>` for the primitive types; such assertions name the element type, as in
`Vec::<usize>::new()`.

## Pipeline

`driver::run` performs one `yscope-linter` run:

1. With `--diff`, it reads the diff (a file, or stdin for `-`) and parses it into per-file
   `LineRanges`. An invalid UTF-8 sequence in the diff is replaced with U+FFFD rather than rejected,
   since only the `+++` paths and the hunk headers are parsed.
2. `source::discover` merges the positional targets, the diff's files and the excludes into a sorted
   list of `SourceFile`s, each with a `LineFilter`.
3. It passes the files to `driver::check` as one `FileGroup`, with the `CheckConfig` of the command
   line.

A `cargo yscope-linter` run builds its `FileGroup`s with `cargo::Plan::new`, one per selected
package, as [Cargo mode](#cargo-mode) describes, and passes them to `driver::check`.

`driver::check` checks the files of each group with a `FileChecker` built from the group's
`CheckConfig`:

1. For each file, it reads the source. A read failure is a fatal `Error`.
2. It skips a file that `source::is_generated` marks, and counts it separately.
3. It runs `FileChecker::check` on every other file.
4. It sorts and deduplicates the diagnostics of all files.

`FileChecker::check` handles one file:

1. `FileContext::new` lexes the file and splits the suppression comments from the other comments.
2. Each enabled rule checks the file through the context, in `RuleId::ALL` order.
3. `FileContext::finish` adds the lex failure as a `parse-error`, locates `allow-item` items,
   extends own-line `allow`s through the statements they precede, drops the diagnostics that
   suppressions cover, and adds the `unused-suppression` and `invalid-suppression` diagnostics.
4. If the file has a `LineFilter::Ranges`, the diagnostics whose anchor span misses it are dropped.

`main` prints the diagnostics to stdout, then a one-line summary to stderr with the numbers of
diagnostics, checked files and skipped generated files. A fatal `Error` stops the run before
anything is printed to stdout and exits with 2. Otherwise the exit code is 1 when there is at least
one diagnostic, including a meta diagnostic, and 0 when there is none.

## Cargo mode

`cargo yscope-linter` replaces the targets of a `yscope-linter` run with the files of a cargo
workspace's packages, and lets each package set its own `CheckConfig`. Everything from
`driver::check` on is shared with the path mode.

Cargo runs a subcommand `cargo-<name>` with `<name>` as its first argument, so `cli::CargoCli` is a
`clap` enum with the single subcommand `yscope-linter`, named `cargo` for the usage line. Running
the binary without that first argument is a usage error.

### Workspace discovery

`metadata::Workspace::load` runs `cargo metadata --no-deps --format-version 1`, with
`--manifest-path` when it is given. It runs the cargo that `$CARGO` names, which cargo sets for its
subcommands, so the same toolchain answers, and `cargo` otherwise. Cargo's stderr is inherited, so
its errors and warnings reach the user as cargo prints them. `--no-deps` keeps the call offline and
fast, and makes `packages` the workspace members.

The tool reads only `packages` (each `name`, `id`, `manifest_path` and `metadata`),
`workspace_default_members`, `workspace_root`, `target_directory` and the workspace `metadata`.
These types don't deny unknown fields, since cargo adds fields over time. A `manifest_path` is
parsed into a `ManifestPath`, which rejects a path without a parent directory as
`Error::InvalidCargoMetadata`, so a package directory is never made up.

`Workspace::select` maps the `PackageSelection` to members:

* `Default` takes `workspace_default_members`. Cargo computes it for the selected manifest with the
  same rules as its own commands, so the tool doesn't reimplement them: a member's manifest selects
  that member, and the root manifest selects `default-members`, the root package, or every member of
  a virtual workspace.
* `Packages` takes the members that `-p` names, by package name. Cargo's package ID specs and globs
  aren't supported.
* `Workspace` takes every member but the ones `--exclude-package` names. `--workspace` takes
  precedence over `-p`, as in cargo.
* A name that matches no member is `Error::PackageNotFound`.

### Package files

`Plan::new` turns each selected package into a `FileGroup`:

* Paths are made absolute against the current directory and resolved lexically (`resolve`), so that
  the excludes, the target directory, the package directories and the diff's paths compare component
  by component.
* The package directory is walked with `source::walk_directory`, which skips what a directory target
  skips, plus the directories that the plan rejects: the workspace's target directory, which can be
  inside a package under any name (`CARGO_TARGET_DIR=out`), and every directory with its own
  `Cargo.toml`. The latter is how cargo bounds a package's files too. It keeps a nested member from
  being linted twice, and keeps a nested non-member, such as a test fixture crate, out entirely.
* A file under any exclude of the package's merged settings is dropped.
* With `--diff`, a file is kept only if the diff changes it, with those lines as its
  `LineFilter::Ranges`. The diff's files outside the selected packages are ignored.
* Each path is made relative to the current directory for output (`relative_to`), with `..`
  components when the package is outside it.

The whole package directory is walked rather than the targets' `src_path` directories, so that the
result equals a path-mode run on the package directories. A file that no target compiles, such as a
stray `.rs` file in a package, is linted as well.

### Settings

`settings::Settings` holds the settings that one source gives, each `None` when the source leaves it
unset: `rule_selectors`, `width`, `skip_tests`, and the `excludes`, which are always a list.
`skip_tests` is a `SkipTests`: `All`, `Off`, or `Listed` with the `RuleSelector`s of a list.

* `Settings::from_table` parses a `metadata.yscope-linter` table into `RawSettings`, a serde struct
  with `deny_unknown_fields` and kebab-case keys. The table is first kept as a `serde_json::Value`
  in `MetadataTable`, so that its errors are wrapped into `Error::InvalidSettings` with the table
  and the manifest named. A JSON position in the whole `cargo metadata` output wouldn't help the
  user. The other keys of `metadata` belong to other tools and are ignored.
* `rules` parses through `RuleSelector`'s `try_from = "String"`, with the same messages as `--rule`.
* `skip-tests` parses through a hand-written `Deserialize` for `SkipTests`, whose visitor takes a
  boolean or a sequence. Each element parses as a `RuleSelector`, so a list has the messages of
  `rules`, and any other type is an error that expects `a boolean or an array of rule IDs`. An
  untagged enum would replace both messages with one that names no variant.
* `width` is a `NonZeroUsize`, so 0 is rejected while parsing.
* `from_table` joins each exclude of a table to the directory of the `Cargo.toml` that declares it.
  The command line's excludes are kept as written, and `Plan::new` resolves every exclude against
  the current directory, so a relative one on the command line is relative to it. `SettingsTable`
  names the table in errors and warnings.
* `overridden_by` keeps each setting of the overriding source when it is set, and appends the
  excludes. `Plan::new` folds the workspace's settings, the package's and the command line's in that
  order, and `check_config` fills the unset ones with the defaults: every rule, `Width::DEFAULT` and
  each rule's default for test code in `RuleId::test_code_mode`.
* A `rules` or `skip-tests` list replaces the one it overrides, as every setting but `excludes`
  does. A package that adds one rule to the workspace's `skip-tests` list repeats the workspace's
  rules.
* `check_config` resolves `skip_tests` into `CheckConfig::test_skipping_rules`: every rule for
  `All`, none for `Off`, and for `Listed` the rules that the selectors name plus the
  `SkippedByDefault` rules. Without a setting, it holds the `SkippedByDefault` rules. `Rule::new`
  gives each checker its `CheckConfig::skips_tests`.
* `Settings::warnings` warns about each deprecated rule in a `rules` or a `skip-tests` list, with
  the key that names it, and about each rule without a test-code mode that a `skip-tests` list names
  by its name or code.

The command line sets `skip_tests` with `--skip-tests`, which takes an optional list, and
`--no-skip-tests`:

* `--skip-tests` is an `Option<Vec<RuleSelector>>` with `num_args = 0..=1`, `require_equals` and
  `value_delimiter = ','`. Bare, it gives an empty list, which becomes `All`. With a value, it gives
  the list, which becomes `Listed`. `--skip-tests=` and an empty entry, as in `ORG001,`, are the
  empty selector, an unknown rule, so an empty list always means the bare flag.
* `require_equals` keeps `--skip-tests ORG001` from taking `ORG001`. It stays a `TARGET`, as it
  would be before the list existed.
* `--no-skip-tests` gives `Off`, and neither flag gives `None`. So the command line overrides a
  `skip-tests` setting in both directions.
* `--skip-tests` overrides itself and `--no-skip-tests` with clap's `overrides_with_all`, so the
  last of them wins, and a later list replaces an earlier one instead of adding to it.
* `LintOptions::warnings` warns about each deprecated rule in `--rule` or `--skip-tests`, with the
  flag that names it, and about each rule without a test-code mode that `--skip-tests` names by its
  name or code.
* `--include-tests`, from when test code was skipped by default, is a hidden flag that has no
  effect. `LintOptions::warnings` warns about it too.
* The `include-tests` setting of the unreleased cargo integration isn't accepted. It is an unknown
  key, whose error lists `skip-tests`.

The path mode never reads `Cargo.toml`. Both command lines turn their shared `SettingsOptions` into
`Settings` with the same `From` impl, and `Cli::into_config` builds its `CheckConfig` through
`Settings::check_config` too, so the mapping and the defaults live in one place.

## FileContext

`FileContext` is what the rules see of one file. It is built once per file and shared by every
enabled rule:

* `comment_lines()`: the lexed comment lines without the suppression candidates and the lines that
  their reasons continue on.
* `syntax_tree(rule_id)`: the `syn::File`, parsed on the first call and kept in a `OnceCell`.
* `optional_syntax_tree()`: the same tree for a rule that can do without it. A parse failure records
  nothing, so it never adds a `parse-error`.
* `is_test_module(rule_id)`: whether the file is an [out-of-line test
  module](#out-of-line-test-modules), decided on the first call with the run's `TestModuleCache`.
* `is_confirmed(rule_id, line)`: whether a statement-level `allow` that names `rule_id`, a rule
  confirmed per statement, covers `line`, as `finish` decides it for a diagnostic without a fn
  header. On the first call, it clones the suppressions and narrows their units as `finish` does
  (see [Suppression internals](#suppression-internals)), and keeps the result in a `OnceCell`.
  [`errors-doc-opaque`](#errors-doc-opaque) uses it before `finish` runs, to tell the confirmed
  sites.

`syntax_tree` returns `None` in two cases, and the rule then checks nothing:

* The file failed to lex. A lex failure is an unterminated literal or block comment, which `syn`
  can't parse either, and the lex failure is already a `parse-error`.
* `syn::parse_file` fails. The context records `rule_id` as skipped, so only the rules that need the
  tree are skipped.

`is_test_module` records `rule_id` when a candidate declaring file can't be read or parsed, since
the verdict may then be wrong.

Both records become one meta diagnostic each in `finish`, whatever the number of rules that asked:

* `syn failed to parse the file (...); errors-doc, symbol-order are skipped`, at the `syn` error.
* `` can't tell whether this file is a `#[cfg(test)]` module: ...; errors-doc, symbol-order check it
  as non-test code ``, at line 1.

The rules are listed in `RuleId::ALL` order, with `is`/`checks` for one rule. A run with only
`errors-doc` keeps the messages it had before the other rules existed.

A file is parsed at most once, and not at all when no enabled rule needs the tree, no `allow-item`
needs its items and no own-line `allow` precedes a line that isn't a comment. So a
`comment-greedy-wrap`-only run parses only the files that have an `allow-item`, such an `allow` or a
[move that fills a line to the width](#rustfmt-hint).

After the lex failure, the comment rule and the suppressions work on the comments lexed before it.

`finish(rule_diagnostics, rule_set)` consumes the context and completes the file's diagnostics, as
step 3 of the [pipeline](#pipeline) describes.

## Rule registry

Every rule is reached through `src/rules/registry.rs`:

* `RuleId` names a rule. `RuleId::ALL` lists the rules in run order, `RuleId::name` gives each its
  kebab-case name, `RuleId::code` its stable `Code`, `RuleId::is_deprecated` its deprecation state,
  and `RuleId::test_code_mode` its `TestCodeMode`: `Unsupported` for a rule without a test-code
  mode, and otherwise `CheckedByDefault` or `SkippedByDefault`, whether it checks test code without
  a `skip-tests` setting. These matches are the single source of truth for the rules' metadata.
  Every current rule but `comment-greedy-wrap` is `CheckedByDefault`. `comment-greedy-wrap` is
  `Unsupported`, so its checker never consults the setting.
  `RuleSelector::named_rule_ids_without_test_code_mode` picks out the selectors that name such a
  rule by its name or code, and naming one in a `skip-tests` list prints a warning.
  `RuleId::is_confirmed_per_statement` tells the rules whose findings only a statement-level
  `allow` that names them by name or code suppresses, which is `errors-doc-opaque` only. See
  [Suppression internals](#suppression-internals).
* `Rule` holds an enabled rule's checker, with its settings and the state it keeps across the files
  of a run. `Rule::new` builds it from the `LintConfig`, and `Rule::check` dispatches a
  `FileContext` to it.

The checkers keep no state across files. The cache of [out-of-line test
module](#out-of-line-test-modules) verdicts is shared by every rule, so `FileChecker` owns it and
lends it to each file's `FileContext`. `TestModuleCache` keeps its interior mutability private. The
`comment-greedy-wrap` checker holds the width, and the other checkers hold `skip_tests`, which
`Rule::new` takes from `CheckConfig::skips_tests` for each rule.

### Codes and selectors

The naming standard and the deprecation policy are user-facing, in
[`docs/rules/README.md`](rules/README.md). In the code:

* `Code` is a `CodeSet` and a number, and displays as `DOC003`. `CodeSet` is `Doc`, `Org` or `Lnt`,
  with its three-letter prefix.
* `DiagnosticKind::code` gives the code of every diagnostic. A rule's code comes from
  `RuleId::code`, and the meta codes `LNT001` to `LNT003` from `DiagnosticKind` itself.
* `RuleSelector` is what `--rule` and a suppression name: `Rule(RuleId)`, matched by name or by
  code, or `Set(CodeSet)`, matched by prefix. `RuleSelector::rule_ids` expands a set to its rules
  that aren't deprecated. `FromStr` is case-sensitive, and rejects a meta code, by name, by code or
  as `LNT`, with `InvalidRuleSelector::MetaCode`. Any other miss is `InvalidRuleSelector::Unknown`,
  whose message suggests the uppercase spelling when that one parses.
* `clap` parses `--rule` through `RuleSelector::from_str`, so an invalid value is a usage error.

The deprecation state is enforced in three places:

* `RuleSet` drops deprecated rules when it is built, so `FileChecker` never builds or runs one.
* `Cli::warnings` returns one warning per deprecated rule that `--rule` or `--skip-tests` names,
  which `main` prints to stderr before the run. `Settings::warnings` does the same for the `rules`
  and `skip-tests` settings of each table.
* `Directive::parse` splits the rules a suppression names into the active and the deprecated ones.
  Only the active ones get a `Suppression`, and `suppression::parse` reports each deprecated one as
  an `unused-suppression`, as [Suppression internals](#suppression-internals) describes.

No rule is deprecated today, so these paths have no unit tests. They are tested through the first
rule that is deprecated.

### Adding a rule

1. Pick the set: `DOC` for a rule about comments and docstrings, `ORG` for one about code
   organization. A rule that fits neither needs a new `CodeSet`, which is a decision for the
   maintainers.
2. Take the next free number in the set: one more than the highest code in it, deprecated rules
   included. Never reuse a number.
3. Add a `RuleId` variant, add it to `RuleId::ALL`, and give it its name in `RuleId::name`, its code
   in `RuleId::code`, `false` in `RuleId::is_deprecated`, its `TestCodeMode` in
   `RuleId::test_code_mode`, and `false` in `RuleId::is_confirmed_per_statement` unless only a
   statement-level `allow` may suppress it (see [Suppression internals](#suppression-internals)).
   `--rule`, `--skip-tests`, suppression parsing, set selectors and the unknown-rule message pick it
   up from there.
4. Add the rule's module under `src/rules/`. Its `Checker` holds the rule's settings and cross-file
   state, and its `check` takes the `FileContext` and returns the rule's diagnostics.
5. Add a `Rule` variant that holds the checker, with its arms in `Rule::new` and `Rule::check`.
6. Give each diagnostic an anchor span that covers every line whose change can create the finding,
   so that the [diff filter](#line-ranges-and-the-diff-filter) keeps it. Set a fn header if a
   suppression above the item should cover it.
7. Add the code and the name to the frozen table of `codes_are_frozen` in `src/diagnostic.rs`.
8. Document the rule in a page under `docs/rules/`, named after the rule and showing its code. Add
   it to the index in `docs/rules/README.md` and to the README's rule table, and add a section to
   this document.

A rule reads the file only through its `FileContext`. When `syntax_tree` returns `None`, the rule
checks nothing; the context reports the `parse-error`. A rule that can skip test code asks
`is_test_module` only when it skips test code, and checks nothing for a test module. Rule-agnostic
helpers belong in `src/syntax/` and `src/doc/`, next to `src/lexer.rs` and `src/markdown/`.

### Deprecating a rule

A rule is never deleted from the registry:

1. Return `true` for it in `RuleId::is_deprecated`. Keep its variant, its name and its code, and
   keep its row in the frozen table.
2. Add tests of the deprecation paths through it: `RuleSet`, set selectors, `Cli::warnings`,
   `Directive::parse` and `FileChecker::check`.
3. Delete its checker module and its `Rule` variant. `Rule::new` then has no checker for it, and its
   arm is unreachable, since `RuleSet` never holds a deprecated rule.
4. Mark it deprecated in the index of `docs/rules/README.md` and in the README, and say on its page
   what replaced it. Keep the page, since its URL is built from the rule's name.

## Comment lexer

`src/lexer.rs` is a hand-written, single-pass state machine over the file's `char`s, with one
character of lookahead (two for the char-versus-lifetime decision). It tracks lines and columns, and
builds no token list. `lex` returns a `Lexed`: the comment lines, an optional `LexError`, and the
end of the file header.

States:

* `Code`: the start of the file, and after any literal or comment.
* Line comment: `//` in `Code`, until the end of the line. It records a `CommentLine`.
* Block comment: `/*` in `Code`. A nested `/*` increments the depth, and `*/` decrements it.
* String: `"`, `b"` or `c"` at a token start, until an unescaped `"`. A `\` skips the next char,
  including a newline.
* Raw string: `r`, `br` or `cr`, then `n` times `#`, then `"`, at a token start, until `"` followed
  by exactly `n` times `#`.
* Char: a `'` or `b'` that starts a char literal, until the closing `'`.

Decisions in `Code`:

* Token start: the `r`, `b`, `c`, `br` and `cr` prefixes count only when the preceding char isn't an
  identifier char, so `bar"` and `for"` never start a literal.
* Raw identifier: `r#` followed by an identifier char is a raw identifier (`r#type`) and stays in
  `Code`.
* Char versus lifetime: after `'`, a next char of `\` starts a char literal (`'\n'`), and so does a
  `'` two chars ahead (`'x'`, `'é'`). Anything else is a lifetime or a label (`'a`, `'outer:`).
* Shebang: a first line that starts with `#!` but not `#![` is skipped.

Nothing inside a string, raw string, char or block comment produces a `CommentLine`, so
`"http://x"`, `r#"// x"#` and `/* // */` are never comments. Block doc comments (`/** */`, `/*! */`)
are not extracted.

A `CommentLine` holds:

* `line` and `marker_column`: 1-based, with columns in Unicode scalar values.
* `marker`: `CommentMarker::{Plain, OuterDoc, InnerDoc}`. `////` and longer runs are `Plain`, as
  rustdoc treats them.
* `num_slashes`: the length of the slash run, so that two markers can be compared without storing
  their text.
* `text`: everything after the marker, without a trailing `\r`.
* `is_own_line`: whether only whitespace precedes the marker.
* `width`: the scalar count of the whole source line, with trailing whitespace removed.

`CommentLine::continues_block` decides whether a line continues the previous one's [block](#blocks).

The lexer also tracks the file header in a small `Header` state machine: leading whitespace, non-doc
comments, inner doc comments and inner attributes (with nested brackets). The first outer doc
comment, outer attribute or other token ends the header, and its position is `header_end`, which
[`allow-file`](#suppression-internals) placement is checked against without a parse.

An unterminated string, raw string, char or block comment stops the lexer with a `LexError` at the
token's start. The comment lines before it are kept.

## Markdown classifier

`src/markdown/` classifies one line's text after its comment marker and the one space that usually
follows it. Both rules use it, so a doc line plays the same role in `comment-greedy-wrap` as in the
`# Errors` parser.

`line.rs` holds the recognizers that the docstring rules read sections by:

* `indent`: the count of leading spaces and tabs.
* `atx_header`: an indent of at most 3, then 1 to 6 `#`, then whitespace or the end of the line. A
  closing `#` run isn't part of the title. `#544)` and `#[derive]` are not headers.
* `Fence::parse`: three or more backticks or tildes after any indent. A backtick fence's info string
  can't hold a backtick.
* `FenceTracker::is_code`: whether a line is a fence line or inside a fenced block. A fence closes
  only on a fence line of the same character, at least as long, with no info string.
* `bullet_marker`: `*`, `-`, `+`, or 1 to 9 digits and `.` or `)`, followed by at least one space or
  tab. Its content indent is the indent, plus the marker, plus that whitespace.
* `link_definition`: `[label]:` with an indent of at most 3 and a non-blank label without brackets,
  where the `:` ends the line or is followed by whitespace.

These accept any indent where a docstring section needs it, such as a nested bullet. They stay as
they are, so the docstring rules don't change with the block-start classifier.

### Block starts

`block_start.rs` is a formal classifier of where a block starts, after [CommonMark
0.31.2](https://spec.commonmark.org/0.31.2/) and the GFM extensions that rustdoc enables through
pulldown-cmark: tables, footnotes, strikethrough and task lists. `BlockStart::parse(line,
preceding)` takes the line's text relative to its container, the list item it is in, and returns
the block the line opens, if any. `Preceding` says what comes before the line, since that decides
which blocks can start:

* `NoParagraph`: the first line of a container, or a line after a blank line or another block.
  Every block can start.
* `Paragraph`: a paragraph line of the same container. Only a block that
  `BlockStart::can_interrupt_paragraph` allows ends the paragraph, and a setext heading underline
  turns it into a heading. Anything else is [paragraph continuation
  text](https://spec.commonmark.org/0.31.2/#paragraph-continuation-text).
* `LazyParagraph`: a paragraph line of a list item that the line isn't indented enough to belong
  to. The line would be a [lazy continuation
  line](https://spec.commonmark.org/0.31.2/#lazy-continuation-line), so it opens a block of its own
  container: any list item, but no setext underline, link reference definition, indented code or
  start condition 7.

The blocks, with the spec section each one follows:

| `BlockStart` | Recognized as | Interrupts a paragraph |
| ------------ | ------------- | ---------------------- |
| `AtxHeading` | 1 to 6 `#`, then a space, a tab or the end ([4.2](https://spec.commonmark.org/0.31.2/#atx-headings)) | yes |
| `FencedCode { fence }` | 3 or more backticks or tildes, no backtick in a backtick fence's info string ([4.5](https://spec.commonmark.org/0.31.2/#fenced-code-blocks)) | yes |
| `BlockQuote` | `>` ([5.1](https://spec.commonmark.org/0.31.2/#block-quotes)) | yes |
| `ThematicBreak` | 3 or more of one of `*`, `-`, `_`, with only spaces and tabs ([4.1](https://spec.commonmark.org/0.31.2/#thematic-breaks)) | yes |
| `SetextUnderline` | `=+` or `-+`, then only spaces and tabs, right after a paragraph line ([4.3](https://spec.commonmark.org/0.31.2/#setext-headings)) | yes, and the paragraph becomes the heading |
| `BulletItem { content_indent, is_empty }` | `-`, `+` or `*`, then a space, a tab or the end ([5.2](https://spec.commonmark.org/0.31.2/#list-items)) | only if not empty |
| `OrderedItem { start, content_indent, is_empty }` | 1 to 9 digits, `.` or `)`, then a space, a tab or the end | only if `start` is 1 and not empty |
| `HtmlBlock { condition }` | start conditions 1 to 7 ([4.6](https://spec.commonmark.org/0.31.2/#html-blocks)) | conditions 1 to 6 |
| `FootnoteDefinition` | `[^label]:`, as pulldown-cmark recognizes it | yes, in pulldown-cmark |
| `LinkReferenceDefinition` | `link_definition` ([4.7](https://spec.commonmark.org/0.31.2/#link-reference-definitions)) | no |
| `IndentedCode` | an indent of 4 columns or more ([4.4](https://spec.commonmark.org/0.31.2/#indented-code-blocks)) | no |

Details:

* Every block but `IndentedCode` allows an indent of up to 3 columns. A tab advances to the next
  multiple of 4 columns, so `\t# x` is indented code.
* A thematic break takes precedence over a list item, so `* * *` and `- - -` are breaks. After a
  paragraph line, a setext underline takes precedence over both, so `---` and `-` are underlines
  there.
* A list item's content indent is the number of bytes before its text: the indent, the marker and
  the whitespace after it. With 5 or more columns of whitespace, the content starts one byte after
  the marker, and the rest is indented code. An empty item's content starts one byte after the
  marker too.
* Columns, in which a tab advances to the next multiple of 4, are a `Column` of their own, and only
  decide which block a line opens. Content indents stay byte counts, since the paragraph machine
  compares them with the byte indents of later lines and slices lines with them. For `- \titem`, the
  content indent is 3, although the text starts at column 4.
* `HtmlBlockCondition` names the seven conditions: `RawText` (`<pre`, `<script`, `<style`,
  `<textarea`), `Comment`, `ProcessingInstruction`, `Declaration`, `Cdata`, `BlockTag` (the 62
  block-level tags of the spec, which pulldown-cmark shares) and `CompleteTag` (a complete open or
  closing tag, then only whitespace). `HtmlBlockCondition::is_ended_by` applies each one's end
  condition to a line.
* A link reference definition is `link_definition`, the same recognizer the docstring rules use. It
  requires whitespace or the end of the line after the `:`, which CommonMark doesn't. A definition
  can't interrupt a paragraph, so the difference never changes where a block starts.
* A table can't be told from one line: it needs its delimiter row. A `|` line opens no block in the
  classifier. GFM tables can't interrupt a paragraph. pulldown-cmark lets a table whose header row
  starts with `|` interrupt one, which the one-line classifier can't see.

### Inline tokens

`inline.rs` reads a whole paragraph, since a code span or a link can span lines.
`ParagraphText::new` takes the paragraph's lines, each without its prefix and surrounding
whitespace, and joins them with one space each, as Markdown renders a line break inside a code span
or link text. `ParagraphText::tokens` splits the text into `Token`s with a hand-written scanner:

* A token is a maximal run without whitespace, except that whitespace inside a code span or a link
  doesn't end it, so the characters glued to either belong to its token.
* `CodeSpan::parse` matches a backtick run with the next run of exactly the same length, as in
  CommonMark. A regex can't, since it needs a backreference, which the `regex` crate doesn't have.
* A link is a `[` and the `]` that `closing_bracket` balances it with, skipping nested brackets,
  backslash escapes and code spans, then a `(dest)` with balanced parentheses, if one follows. A
  `[ref]` after the text is a glued link of its own, so a reference link is one token too.
* A backslash before ASCII punctuation escapes it, so `` \` `` and `\[` open nothing. A backtick run
  without a closing run, or a `[` without a matching `]`, is plain text.

A `Token` has its `text`, its `width` in scalars, its `start` and `end` as `TextPosition`s (a line
index and a byte offset in that line), and its `split_kind`: whether the first line break inside it
falls in a `CodeSpan` or a `Link`, or `None` if the token is on one line. `Token::pieces` splits a
token at its whitespace into single-line tokens. The scanner knows nothing about widths, so a
formatter that refills a paragraph can reuse it: strip each line's prefix, place the tokens
greedily, replace a token wider than a line by its pieces, and add the prefix back.

`doc/links.rs` resolves references with the same `CodeSpan::parse` and `closing_bracket`.

## comment-greedy-wrap

The user-facing rule, with an example of every exemption, is in
[`docs/rules/comment-greedy-wrap.md`](rules/comment-greedy-wrap.md). The `Checker` runs these steps:
`paragraph::blocks` splits the comment lines into blocks, `paragraph::prose_paragraphs` finds the
prose paragraphs of two or more lines in each block, and `ParagraphText::tokens` splits each
paragraph into tokens. Then the fit test runs on each pair of consecutive lines of a paragraph, and
the split-token check on each token.

### Fit test

A pair `(L, N)` is a violation when, for some `k >= 1`,

```text
width(L) + 1 + width(first_tokens(N, k)) <= width
```

and the rest of `N` after its first `k` tokens is empty or opens no block, by `BlockStart::parse`
with the paragraph's `Preceding`. A rest that opens a block would leave the moved tokens' line
followed by a list item, a heading or another block, so the fill would change the Markdown.

`width(L)` is `CommentLine::width`, the rtrimmed width of the whole source line (indent, marker and
text). `first_tokens(N, k)` is `N`'s body from its first token to the end of its `k`-th token,
whitespace included. The diagnostic names the smallest valid `k`, in the `first word` form for 1
and the `first <k> words` form otherwise.

`N`'s tokens are the paragraph's tokens that are on `N`, taken in order:

* A token no wider than `N`'s capacity, the width minus `N`'s prefix (`CommentLine::width` minus
  the trimmed body's width), is one token of `N`.
* A wider token is replaced by its `pieces`. The pieces on lines before `N` are skipped.
* The list ends at the first token that doesn't start and end on `N`: the rest of a split token
  that fits on a line, which the split-token check reports, a token that runs on to the next line,
  or the next line's first token.

A piece wider than the room ends the search like any other token, so a long URL is never flagged.

The diagnostic is at `L`'s marker column. Its anchor span is `L` through `N`, since a change to
either line can create the violation.

### Split tokens

A token whose `split_kind` is set, and that is no wider than the capacity of the line after the one
it starts on, is split although it fits on a line. It gets the `code span ... is split across lines`
or `link ... is split across lines` diagnostic, at the marker of its first line, with an anchor span
over all of its lines. The pairs it spans get no fit-test diagnostic, since their next line starts
with its rest.

rustfmt fills the first paragraph of a list item at whitespace (its `ItemizedBlock`), with `*`, `-`
and `+` bullets and 1- or 2-digit ordered items, so it splits code spans and links there and splits
them again after a manual fix. `ProseParagraph::start` is `ProseStart::ListItem` for a paragraph
that starts on a `Bullet` line, and a split token in one gets a hint to reword the item instead,
like the rustfmt hint below.

### rustfmt hint

Nightly rustfmt wraps the comments in a vertical list of fields or parameters one column early
([rust-lang/rustfmt#6180](https://github.com/rust-lang/rustfmt/issues/6180)): its
`rewrite_aligned_items_inner` reserves a column for the separator. A line filled to exactly the
width there is wrapped again by rustfmt, so the rule and rustfmt can't both be satisfied, and the
paragraph has to be reworded. The rule stays strict at the width everywhere, but its message says
so.

`Checker::check` first finds every under-filled line. Only if some move fills a line to exactly the
width does it ask for `optional_syntax_tree`, and `rustfmt_lists::early_wrap_lines` collects the
lines strictly between the delimiters of every `FieldsNamed`, `FieldsUnnamed` and fn `Signature`
parameter list. These cover the fields of structs, unions and enum variants, named and tuple, and
the parameters of fns, methods and trait method declarations, including plain `//` comments and a
comment after the last field. A diagnostic whose move fills its line to the width, on a line in
those ranges, gets the hint. A file that fails to parse gets no hint and no `parse-error`. Comments
inside array literals, which rustfmt wraps early too, get no hint.

### Blocks

A block is a maximal run of own-line comments on consecutive lines with the same `marker`,
`num_slashes` and `marker_column` (`CommentLine::continues_block`). Two lines in different blocks
are never in the same paragraph.

A trailing comment is a block of its own, so it is never checked. Suppression candidates, and the
lines that the reasons of own-line ones continue on, are removed from the comment stream before the
rule runs, so a suppression comment leaves a gap in the line numbers and always ends a block.

### Line kinds

Each line's body is its `text` without one leading space. `Body::kind(container_indent, preceding)`
classifies it, trying these kinds in order:

1. `Blank`: empty after trimming.
2. `TableRow`: starts with `|` after trimming.
3. `LinkDef`: `link_definition` matches the body.
4. The block that `BlockStart::parse` finds in the body's text after `container_indent`, with
   `preceding`:
   * `AtxHeading` is `Header`, and `FencedCode` is `Fence { fence }`.
   * `BlockQuote`, `ThematicBreak` and `SetextUnderline` keep their names.
   * `BulletItem` and `OrderedItem` are `Bullet { content_indent }`, with the content indent in
     bytes, counted from the start of the body.
   * `HtmlBlock` is `Html { condition }`.
   * `FootnoteDefinition` and `LinkReferenceDefinition` are `LinkDef`.
   * `IndentedCode` falls through, since the paragraph machine treats indented text by its indent.
5. `Tagged`: starts with one of `NOTE`, `TODO`, `FIXME`, `SAFETY`, `XXX`, `HACK`, `WARNING` or
   `IMPORTANT`, followed by `:`.
6. `Formula`: a first token of identifier characters, `.`, `:`, `[`, `]`, `(` and `)` that starts
   with a letter or `_`, then one of `=`, `==`, `!=`, `<=`, `>=`, `+=`, `-=`, `*=`, `/=`, `:=`, `->`
   or `=>` as the second whitespace-separated word, then more text.
7. `Text`: anything else, including `<https://...>` autolinks and inline HTML.

`TableRow`, `LinkDef`, `Tagged` and `Formula` are the rule's own exemptions. They apply whatever
precedes the line, although in Markdown a table row, a definition, a tag or a formula continues a
paragraph.

### Paragraph machine

`ParagraphMachine` walks one block from top to bottom. It is created per block, so its state never
crosses a block boundary. It keeps:

* `paragraph`: the current paragraph, if any. It is `Prose { continuation_indent, start }`,
  `LinkDef { def_indent }`, `Preformatted`, `Html { condition }` or `FencedCode { fence }`.
* `list_indents`: the content indents of the list items still open, in increasing order. A list item
  stays open across blank lines, so a loose item's later paragraphs are still prose.

`step` moves the machine to the next line `N` and returns a `Step`: `N` continues the previous
line's paragraph, ends it, or underlines it as a setext heading. `prose_paragraphs` keeps the lines
of the current paragraph and drops them on an underline, so no line of a setext heading is checked.

A line at the continuation indent of the current `Prose` paragraph is classified with that indent as
its container and `Preceding::Paragraph`, or `Preceding::LazyParagraph` if the paragraph starts with
a `ProseStart::LazyContinuation` line. Any other line is classified with `Preceding::NoParagraph`,
inside the deepest open list item whose content indent is at most the line's indent. `N` is joinable
only when it is a `Text` line at the continuation indent of a `Prose` paragraph. Every step also
updates the state:

* A line inside a fence ends the paragraph, and a matching fence line closes the fence.
* A line inside an HTML block is raw. The line that meets the block's end condition closes it.
* `Fence` opens a fence and ends the paragraph.
* `Blank`, `TableRow` and `BlockQuote` end the paragraph.
* `ThematicBreak` ends the paragraph and closes the list items deeper than its indent.
* `Html` opens an HTML block, unless its first line already meets the end condition.
* `Header` and `SetextUnderline` end the paragraph and close every list item.
* `Formula` starts a one-line `Preformatted` paragraph, so it is joined with neither neighbor.
* `LinkDef` starts `LinkDef { def_indent }`. The following `Text` lines indented deeper than
  `def_indent` are its target and are never checked.
* `Bullet` closes the list items deeper than its own indent, pushes its content indent, and starts
  `Prose` at that content indent.
* `Tagged` starts `Prose` at its own indent.
* A `Text` line that doesn't continue the paragraph starts a new one. With indent 0, it starts
  `Prose { continuation_indent: 0 }` and closes every list item. With an indent in `list_indents`,
  it starts `Prose` at that indent and closes the deeper items. With any other indent, it starts
  `Preformatted`.

A `Text` or `Tagged` line starts a `Prose` paragraph as a `LazyContinuation` when the paragraph
before it is prose in a deeper list item than the line's container. Markdown makes such a line a
lazy continuation of the item, so a following `2.` starts a sibling item there, while after a
paragraph of the same container it continues the paragraph.

### Design notes

A pairwise check, which looks only at the two lines of a pair, gives false positives on the y-scope
code bases. The machine's state exists to avoid them:

* A header is never filled, and nothing is pulled up onto it, in either direction. A pairwise check
  flags `/// # Returns` followed by prose.
* Headers are ATX headers with an indent of at most 3 and whitespace after the `#` run. Any line
  starting with `#` would make `// #544).` after `// TODO: ... (see` a header.
* A fence closes only on a matching fence line, so `~~~` inside a backtick fence is code.
* Indented text outside a list item is `Preformatted`, which covers aligned case lists in plain
  comments such as `// index 0: alive EM, terminated -> removed`.
* `Formula` covers pseudo-code written one statement per line, such as `// deadline = now - 900ms`
  in `components/spider-storage/src/task_instance_pool.rs`.
* `Tagged` makes a `// NOTE:` line stacked under another comment start its own paragraph.
* `LinkDef` keeps the long target of an intra-doc link reference definition from being treated as
  prose.

A trailing `:` is deliberately not a boundary, in plain and doc comments alike. A list after a colon
is written as bullets or as indented, preformatted lines (see [Rejected
alternatives](#rejected-alternatives)).

`BlockQuote`, `ThematicBreak`, `SetextUnderline`, `Html`, `+` and `N)` bullets and `~~~` fences have
no use in the y-scope code bases. They stay because the block-start classifier follows CommonMark,
and none of them misfires.

The paragraph machine and the fit test share one definition of where a block starts. The machine
asks whether `N` opens a block after `L`, and the fit test asks whether the rest of `N` would, after
the same `L`. So a line that the machine joins as continuation text is never made a block by a
move, and a fill that the rule asks for never changes the rendered structure. Before the classifier,
the fit test moved only the first word, and Spider's
`components/spider-storage/src/state/test_utils.rs` had a false positive: moving `` `num_children ``
up left ``- 1`, in order.``, a list item that splits the code span.

Classification is relative to the open list item, as in CommonMark. A list item indented by 4 or
more columns from its container is indented text, not a nested item, and starts a `Preformatted`
paragraph like any other indented text outside a list item.

## errors-doc

The accepted documentation format, the findings and their messages are in
[`docs/rules/errors-doc.md`](rules/errors-doc.md). This section describes how the rule derives what
a body returns and compares it with what its docstring says.

The model has three parts:

* The [section parser](#parsing-the--errors-section) turns the `# Errors` section into its shape,
  the bullets of its `Returned directly` subsection (heads and `as` targets) and of its
  `Forwarded from calls` subsection (callees and `as` targets), and format findings.
* The [body scan](#body-scan) turns the fn body into obligations (what must be documented), opaque
  sites (where an error leaves a scope unattributed, which
  [`errors-doc-opaque`](#errors-doc-opaque) reports), and weaker facts used only to keep bullets
  from going stale.
* The [comparison](#comparison) pairs the two sides with the [matching
  rules](#symbol-paths-and-matching), per subsection, and reports missing, stale and misplaced
  documentation and `as` clauses that don't fit the mapping.

The format is phases A to C of
[y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23). Phase B added the
presence check of `Forwarded from values`, which [`errors-doc-opaque`](#errors-doc-opaque) runs, and
dropped the relaxations of the reverse checks beside opaque sites and unresolved mappers. Phase C
added the heuristic for [closures passed to calls](#closures-passed-to-calls), [spawned
tasks](#spawned-tasks), and the constraints of [pass-through and error-building
helpers](#helper-and-pass-through-resolution).

### Stages

`errors_doc::Checker::check` runs these stages on each file:

1. It gets the syntax tree from the `FileContext`, or checks nothing.
2. If it skips test code, it asks the `FileContext` whether the file is an [out-of-line test
   module](#out-of-line-test-modules). A test module is skipped. A declaring file that can't be read
   or parsed gives a `parse-error` at line 1, and the file is checked unless another candidate marks
   it as a test module.
3. It builds the [`FileIndex`](#file-index) and its qualifier links.
4. `items::collect` walks the file for checkable fns.
5. For each fn, `doc_lines::collect` and `errors_section::parse` find its section. A fn without one
   is skipped, unless `errors_section::misspelled_header` finds an `# Errors:` or `# Errors :`
   header, which gets a finding that names the header's level.
6. A trait method declaration (`FnItem::is_declaration`) gets `contract_findings`: its section is
   a contract, either only a `Returned directly` subsection, whose heads aren't compared with any
   body, or exactly `IMPLEMENTATIONS_SENTENCE`. Prose before the subsections is reported, as is a
   call bullet.
7. A fn without a scanned block, such as an `impl Future` fn without an async tail, gets only the
   section's format findings.
8. Any other fn's block is scanned by `body::scan`, and `FnCheck::findings` compares the section
   with the body's facts.
9. `items::collect_unfailing` walks the file for the fns whose return type shows that they can't
   fail, as `types::error_free_return` decides. Each one whose docstring has an `# Errors` section,
   as `errors_section::parse` finds it, gets one finding at the section's header,
   `stale_section_finding`, that says the fn returns nothing or never returns, with the header's
   level. No format or body finding is made for these fns.

Every `errors-doc` diagnostic has the whole fn as its anchor span, from its first attribute or doc
line to its closing brace, and the fn's header as its fn header, from its first attribute or doc
line through its `fn` keyword.

### Item walk

`ItemWalker` implements `syn::visit::Visit` over the file with a stack of `ItemContext`s, each
holding the self names, the generic type parameters, whether its fns are associated, and the self
type of a trait impl:

* `visit_item_impl` pushes the self type's last segment and the trait's name as self names, with the
  impl's type parameters, and marks the context as associated. For a trait impl, it also records
  the self type's last segment as `trait_impl_self_type`, unless the self type isn't a path or is a
  type parameter of the impl, as in `impl<T: Inner> Outer for T`.
* `visit_item_trait` pushes the trait's name, with its type parameters, as an associated context.
* `visit_item_fn`, `visit_impl_item_fn` and `visit_trait_item_fn` record the fn, then recurse into
  its body in a fresh, non-associated context. So nested fns, impls and modules are checked on their
  own, while the body scanner never enters them.
* If the rule skips test code, every item with `#[cfg(test)]` (or a `cfg(all(..))` that requires
  `test`) is skipped without recursion, and so is a fn with an attribute whose last segment is
  `test` (`#[test]`, `#[tokio::test]`).

A fn is collected when its return type is a `Type::Path` whose last segment ends with `Result`
(`Result`, `io::Result`, `DbResult`), which covers `async fn`. A return type of `impl Future<Output
= R>`, with any further bounds, also counts when `R` is such a path. The scanned block is then the
`async` block that the fn's block ends with, and without such a tail the fn has no scanned block.

Any other fn that isn't skipped is an `UnfailingFn` when `types::error_free_return` reads its return
type as one that can't carry an error: none, an empty tuple or `!`, after parentheses, or an
`impl Future` whose `Output` is one of these, recursively. `ErrorFreeReturn::Nothing` and
`ErrorFreeReturn::Never` tell which. An `UnfailingFn` records the fn's name, attributes, ending,
anchor and header, which `fn_lines` computes for both kinds of fn. `collect` and
`collect_unfailing` run the same walk and keep one list each, so `FileIndex` and
`errors-doc-opaque` are unchanged.

Each `FnItem` records:

* `block`: the scanned block, or none for a trait fn without a default body.
* `is_declaration`: whether the fn is a trait method without a default body. An `impl Future` fn
  without an async tail has no block either, but isn't a declaration.
* `own_error_type`: the `Result`'s second generic argument (`CacheError` in
  `Result<Vec<Publication>, CacheError>`), with `Self` spelled as the impl's self type (`Error` for
  `Result<T, Self>` in `impl Error`), or `anyhow::Error` for a one-argument `anyhow::Result`,
  and for a one-argument `Result` where `anyhow::Result` is imported under its own name. The import
  is found by `imports_anyhow_result` in the `use` trees of the file and of the inline modules
  around the fn; a rename, a glob and a type alias don't count.
* `is_anyhow`: whether `own_error_type` is exactly `anyhow::Error`.
* `param_names`: the parameters that are plain identifiers.
* `module_path`: the names of the inline modules around the fn, outermost first, from a stack that
  `visit_item_mod` pushes and pops. A fn in another fn's body keeps the path of its module.
* `self_type_path` and `trait_path`: the impl's self type and the implemented trait as written,
  each a `WrittenPath`, or the enclosing trait's name inside a `trait` block, which
  [`PathResolver`](#symbol-paths-and-matching) resolves. A self type that is a type parameter of
  the impl has none.
* `callable_params`: those whose type is a fn pointer, an `impl` or `dyn` type bounded by a trait of
  `CALLABLE_TRAITS`, a type parameter with such a bound (inline or in the `where` clause), or a
  reference, `Box` or `Pin` of one of these.
* `callable_param_outputs`: the outputs that each callable parameter's bounds declare, which
  [Closure values](#closure-values) reads.
* `scope`: the `SymbolScope` built from the context's self names and the generic type parameters of
  the context and the fn. `is_generic_param` tells whether a name is one of them.
* `is_associated` and `trait_impl_self_type`, used by the [recursion rule](#callees), and
  `impl_self_type`, which tells whether `Self` in a closure's declared return type may be a
  `Result`.
* `anchor` and `header`: the line spans of the diagnostics.

### Out-of-line test modules

The `#[cfg(test)]` skip of the item walk only sees inline modules. A file declared in its parent as
`#[cfg(test)] mod tests;` is skipped too, by `syntax/test_code.rs`. A file is a test module when its
declaring file has a top-level `mod name;` item with `#[cfg(test)]`, or when the declaring file is
itself a test module.

The declaring file is the first existing candidate that declares the module:

* For `D/S.rs`: `D/mod.rs`, `D/lib.rs`, `D/main.rs` and `D.rs`, declaring `S`.
* For `D/mod.rs`: the same candidates one directory up, declaring `D`'s last component.
* `lib.rs`, `main.rs` and the files directly under `src/bin/` are crate roots and have no declaring
  file.

Each candidate is read and parsed at most once per run, and each verdict is cached. A missing
candidate is skipped silently. A candidate that exists but can't be read or parsed is skipped too,
and the verdict carries it as a problem. `#[path = "..."]` attributes are not followed.

### Doc lines

`doc_lines::collect` turns every `#[doc = "..."]` attribute with a string literal value into
`DocLine { text, line, column }`, with one leading space removed. A multi-line value is split on
`\n`:

* When the literal spans as many source lines as the value has lines (a `/** */` block, or a literal
  with real line breaks), each doc line gets its own source line.
* Otherwise, such as an escaped `\n` in `#[doc = "a\nb"]`, every doc line gets the literal's line.

Non-literal values (`include_str!`) are skipped.

### Parsing the `# Errors` section

`errors_section::parse` returns an `ErrorsSection`, or `None` when the docstring has no `# Errors`
section. `errors-doc-opaque` gates on that `None` too, so `parse` returns a section of any shape.

Section selection and line grouping are rule-agnostic, in `doc/section.rs`:
`section::find(doc_lines, title)` returns a `DocSection` (header position, level, body line range,
duplicate headers), `DocSection::content` groups its body into a `SectionContent`, and
`DocSection::split` splits it into a preamble and subsections first. The rules below hold for any
title; `errors-doc` uses `Errors`, and `tuple-returns-doc` uses `Returns`.

Section selection:

* Headers are ATX headers outside fences. An Errors header's title is exactly `Errors`.
* The section starts at the first Errors header of the smallest level.
* When a header of a smaller level precedes it, the Errors header belongs to that other section, and
  the fn has no `# Errors` section. A `## Errors` under `# Returns` documents the items of a
  returned stream, not the fn.
* A second Errors header of the same level gets a duplicate-section format finding.
* The section ends at the next header of the same or a smaller level. Deeper headers stay in it, and
  fenced blocks inside it are skipped.

`DocSection::split(doc_lines, definitions, is_subsection_title)` starts a subsection at every
header one level below the section's, and at a deeper header whose title `is_subsection_title`
accepts. Each runs to the next subsection header, and the lines before the first are the preamble.
Other deeper headers stay in the part they are in, as prose. The headers right after the section
whose titles are accepted, such as `# Returned directly` right after `# Errors`, start subsections
too, each running to the next header of its own or a smaller level, or to the next accepted one.
`errors-doc` accepts the three titles and those that differ from one only in case or by a trailing
`:`.

Link reference definitions are collected from the whole doc, not only the section, because they
usually sit at the very end. A definition's target may be on the following indented lines.
Definition lines are never bullets or prose.

Inside each part, lines are grouped into prose paragraphs, top-level bullets (at the part's smallest
bullet indent) and sub-bullets (deeper bullets, which belong to the preceding top-level bullet). A
bullet's continuation lines are joined with one space, so a bullet split across lines is parsed as
one string. Each top-level bullet also records `follows_prose`, whether a prose paragraph comes
right before it, and `num_prose_before`, the number of prose paragraphs of the section before it.
The [parameter sections](#parameter-sections) split their lists at `follows_prose`, and
[tuple-returns-doc](#tuple-returns-doc) finds the list right after the intro by `num_prose_before`.

`doc/links.rs` finds the references in a joined string, in order:

* `` [`code`] ``, `` [`code`](target) `` and `` [`code`][ref] ``: link references whose path is the
  code text.
* `[text](target)` and `[text][ref]` with a non-code label: link references whose path is the
  target, or the definition's target.
* `` `code` `` outside a link: a `ReferenceKind::BareCode` reference. A one-segment bare code span
  starts a `Forwarded from calls` bullet for a callable parameter, such as `` `tx` ``.

The section's `SectionShape`:

* `Subsections`, when the split found a subsection, known or not.
* `NoSubsections { is_contract_sentence }`, for prose or bullets without a subsection, and whether
  the content is exactly `IMPLEMENTATIONS_SENTENCE`. It documents nothing, so the body's error
  sources are reported as missing beside the section's own finding.
* `Empty`.

The preamble's top-level bullets, before the first subsection or in a section without subsections,
each get a `BulletOutsideSubsection` finding and document nothing. `Returns an error if:` has no
meaning of its own: it is preamble prose like any other.

`SectionReader::read_subsection` reads each subsection of a `Subsections` section: an unknown title
gets a finding and is read as the title it resembles, or not at all; a wrong level, an order
violation and a second subsection of a kind get findings, and the second's bullets join the first's;
an empty `Returned directly` or `Forwarded from calls`, and a `Forwarded from values` without
content, get findings. Preamble prose is kept in `preamble_prose` for the contract check. `Forwarded from values` content
and the prose of every subsection aren't read. A header deeper than a `Forwarded from values` header
that `split` takes for a subsection because its title resembles a known one, such as
`### Forwarded From Calls`, is content of `Forwarded from values` unless its title is exact.

`read_direct_bullet` reads a `Returned directly` bullet into a `DirectBullet { head, as_targets,
status, position }`:

* A link or a one-segment code span at the bullet's start followed by `'` documents a call, which
  `read_call_bullet` reads as misplaced.
* The head is a link at the bullet's start, or the bullet gets `UnlinkedHead`.
* Heads joined by `or`, `and` or commas get `MultipleHeads`, and each is documented.
* An `as` clause, `, as [` followed by targets joined by ` or `, gives `as_targets`. A target that
  isn't a linked path, such as `[..]`, gets `UnlinkedAsTarget`. What follows is free text.
* `returned from` right after a single head (`RETURNED_FROM`, the two words after whitespace and
  each followed by whitespace or the end, so a wrapped line still matches) is reserved:
  `read_builder_bullet` reads the callable after it, a link or a one-segment code span, into a
  `BuilderBullet { head, builder, is_code_span, as_targets, status, position }`, with an optional
  `as` clause after the callable. Without such a callable, the bullet gets `UnnamedBuilder`, and
  its head is a `Malformed` direct bullet, so it documents what it names with no other finding.
  ``[`E`] if returned from ..`` is free text, and the clause isn't read after several heads.

`BuilderBullet`s are kept apart from `DirectBullet`s, in `ErrorsSection::builder_bullets`, so the
twenty-odd readers of `direct_bullets` in the comparison, for coverage, stale heads, data heads,
mapped heads and `anyhow` heads, never see them, and a builder bullet never documents a `Direct`
error nor a plain head a `ReturnedFrom`, except as the old form that `check_builders` reports.

`read_call_bullet` reads a `Forwarded from calls` bullet into a
`CallBullet { callee, as_targets, status, position }`: a link, or a one-segment code span, at the
start (else `UnnamedCall`, with the bullet's one-segment code spans for a parameter suggestion),
followed by `'s errors` (else `MalformedCallBullet`, whose `CalleeReference` keeps the code span),
an optional `as` clause, and the end, a `.` or a comma with free text. Several callees get
`MultipleCallees`, a type-like callee gets `ForwardNamesType`, and a link followed by a condition
marker, a `:`, an `as` clause, `returned from` or nothing documents an error, which
`read_direct_bullet` reads as misplaced. `read_call_bullets` reports a plain bullet after an `as`
bullet with `CallBulletOrder`.

A bullet's `BulletStatus` is `Placed`, `Misplaced` (in the other subsection, which the comparison
reports) or `Malformed` (with a format finding). Misplaced and malformed bullets document what they
name, so the body's obligation isn't missing too, but get no other finding.

The resulting `ErrorsSection` holds the header position and level, the shape, the first content
position, the preamble prose, the subsection headers, the direct, builder and call bullets, and the
format findings.

### Symbol paths and matching

Every name on either side becomes a `SymbolPath`, a list of identifier segments
(`src/syntax/symbol_path.rs`). Normalization applies to doc text and `syn` paths alike:

* Generic arguments are stripped (`Foo::<T>::bar` is `Foo::bar`), and so is a trailing `()`. A
  trailing `!` stays on the last segment, so a macro's path never equals a fn's (`write!` isn't
  `write`).
* A leading `::`, `crate`, `self` or `super` is stripped, repeatedly. `WrittenPath` keeps beside
  the path whether it was rooted: written with a leading `::`, `crate` or `super`
  (`is_rooted_text` for doc text, `is_rooted_syn_path` for `syn` paths). Call bullets and direct
  bullets carry it as `is_rooted`.
* `<T as Trait>::f` becomes `Trait::f`.
* `SymbolScope::normalize` drops a qualifier that is a generic type parameter of the fn or its impl
  or trait, so `T::new` becomes `new`.

The qualifier is the second-to-last segment. `SymbolScope` decides when two paths of errors, `as`
targets and mentions name the same symbol:

* Two qualifiers are equal when they are the same identifier, or when both are in the `Self` set:
  `Self`, the impl's self type, the implemented trait in `impl Trait for X`, and the trait's name
  inside a `trait` block.
* Two paths match exactly when their last segments are equal and, if both are qualified, their
  qualifiers are equal. So a method call, which has no qualifier, matches a documented
  `Type::method` by its last segment.
* Two paths match loosely when their last segments are equal, both are qualified, and the file's
  `QualifierLinks` link the qualifiers.
* For mentions only, a documented path also matches any prefix of a body path, so
  `syn::Error::new_spanned` mentions `syn::Error`.

`QualifierLinks` links two different qualifiers when one of them is a trait name, or one is an alias
of the other:

* A trait name is a trait the file declares or implements, or a name that a `use` item imports and
  that the file never names again. A trait imported only to call its methods looks like that.
* An alias is a `use X as Y` rename or a `type Y = X` alias.

`pair_by(facts, documented, matches_first, matches_second)` pairs body facts with documented paths
in two passes:

1. Pair every fact and documented path that `matches_first` matches.
2. Pair the facts left without a pair with the documented paths left without one that
   `matches_second` matches.

Each fact and documented path is a `Keyed { key, item }`, and `pair_by` returns the set of paired
documented keys and the set of paired (fact, documented) key pairs. A fact's key names its
obligation and error, or its obligation for a callee. A documented path's key is its bullet's index
among the direct or the call bullets. So the callers never align parallel vectors by index.

`SymbolScope::pair` pairs errors with the heads of direct bullets with `pair_by`: exactly first,
then loosely. A fn that returns both `A::X` and `B::X` and documents both still has each paired with
its own bullet.

Callees are paired by the paths that the file resolves (`src/rules/errors_doc/resolve.rs`). Each
spelling of a callee is a `CalleePath { path, form, is_rooted }`, whose `CallForm` the scan sets:

* `Path`: a call written as a path, a macro, a fn path that a `let` binds, or a query builder's
  method that `method_path` qualifies, such as `QueryAs::fetch_all`.
* `Generic`: a path whose first segment is a type parameter in scope, or `<T>::f`.
* `Method`: a method call on a receiver other than `self`, and the earlier methods of a chain.
* `SelfMethod`: `self.f()` of a method that the file doesn't define for the fn's own type, as
  `is_own_method_call` decides.
* `OwnMethod`: `self.f()` of a method that the file defines for the fn's own type, and the
  `Self::f` spelling of a possibly recursive `self.f()`.
* `Local`: a callable parameter or a local binding, including a `let` closure called by name.

The path of `self.f()` stays `f`, so helper lookup and the recursion checks read the path as
written. `CalleePath::display` gives `Self::f` for messages, and `CalleePath::suggested` gives
`<type>::f` for a `Method`. `CalleeSpellings` holds a callee's spellings, the primary one first, in
`ObligationKind::{Forward, Either, EitherUnknown}`, and `BodyFacts::nested_callees` holds
`CalleePath`s.

`PathResolver::new(file_index, fn_item)` collects the `use` items and items of the fn's body into a
body scope, outside nested items, and resolves the impl's self type and the trait as
`FnItem::self_type_path` and `trait_path` write them. `resolve(path, is_rooted)` gives a `Target`:

1. `Self::f` in an associated fn is `Own`. Any other path through `Self` is `Unresolved`.
2. A rooted path is `Full { path, anchor: Rooted }`, not looked up.
3. The first segment is looked up in the body scope, then in the fn's module scope, then in each
   enclosing module's scope while the scope inside it `inherits_parent`. An `Import` gives the
   imported path followed by the rest, rooted or relative as the import is, and also relative when
   the import's first segment is declared in the same scope. `Declared` gives the path, relative.
4. Not found or `Ambiguous` is `Unresolved(path)`.
5. A `Full` whose parent equals the resolved self type or trait is `Own`. If those don't
   resolve, the written parent must equal them, or a rooted parent must be them inside modules.

Two `Full` targets are equal (`full_paths_equal`) when their paths are equal, or when one is rooted,
the other relative, and the rooted path is the relative one inside modules
(`SymbolPath::is_inside_modules`: the segments before it start with a lowercase letter or `_`).

`matches_call(fact, bullet)` is the first pass. The last segments must be equal, then:

* `Method` and `SelfMethod`: the bullet is qualified, with any qualifier.
* `OwnMethod`: the bullet resolves to `Own`, or it is `Unresolved` with a qualifier in the `Self`
  set.
* `Path` that resolves: `Own` equals `Own`, and `Full` equals a `Full` or an `Unresolved` bullet
  taken as written. `Own` never equals `Full`.
* Anything else (`Path` that doesn't resolve, `Generic`, `Local`): a one-segment call matches; a
  qualified call needs a bullet whose full or written path has the same qualifier, or both in the
  `Self` set.

`matches_linked(fact, bullet, links)` is the second pass, for `Path` and `Generic` facts: equal last
segments, both qualified as written, different qualifiers, and `links` links them. The links are
`FileIndex::call_qualifier_links`, which leave out the `use .. as ..` renames that resolution
follows. `FnCheck::pair_calls` runs both passes with `pair_by` for the call bullets and for the
direct bullets whose head names a function, and `is_stale_forward` runs them for the nested
callees.

So `ServerConfig::from_yaml_file(..)?` is paired with `` [`YamlConfig::from_yaml_file`] `` when the
file imports `YamlConfig` and never names it again. But `Storage::load()?` documented as ``
[`Cache::load`] `` stays unpaired, which is a missing forward plus a stale one, and so does
`storage::JobState::try_from(..)?` documented as `` [`JobState::try_from`] `` under
`use spider_core::JobState;`.

A stale call bullet's finding names the spellings (`CalleePath::suggested`) of the callees of the
same last segment that no call bullet documents: the obligations' callees in position order, then
the nested callees in the order of their spellings, each once.

### File index

`FileIndex::build` indexes a parsed file once, for every fn in it:

* `helper_fns(name)`: every fn item in the file (free, inherent, trait impl and trait default) with
  that name, with its signature, its body, its owner (the last segment of its impl's self type, its
  trait's name, or none for a free fn) and its `HelperKind` (`Free`, `Inherent`, `TraitImpl` or
  `Trait`), which the location rule of [pass-through and error-building
  helpers](#helper-and-pass-through-resolution) reads, the generics of its impl or trait, and the
  index of the inline module it is declared in, among the `module_paths` that `visit_item_mod`
  records (the root is 0).
* `declared_return(helper_fn, is_future)` and `is_alias_name(name)`: what a fn's declared return
  type tells, with the file's `type` aliases and `use .. as ..` renames as opaque names, which
  [Closure values](#closure-values) reads.
* `free_fns_in_scope(name, module_path)`: the `HelperKind::Free` fns named `name` whose module path
  is a prefix of `module_path`, only those of the longest such prefix. So a fn of the calling fn's
  own module wins over one of a module around it, and a fn of a nested or sibling module, such as a
  `#[cfg(test)] mod tests`, is out of scope. `use` items aren't followed.
* `identifier_counts`: how often each identifier appears in the file, including inside macro bodies.
  The imported-only trait rule of `QualifierLinks` uses it.
* `has_inherent_fn(type, name)`: whether an inherent impl of the file whose self type's last
  segment is `type` has a fn named `name`. The [recursion rule](#callees) uses it.
* The trait names, `use` imports and aliases of `qualifier_links()`, and those of
  `call_qualifier_links()`, which leaves out the `use .. as ..` renames.
* `module_scope(module_path)`: the `ModuleScope` of an inline module, by the names of the modules
  around it, which `visit_item` fills outside fn bodies (`fn_depth` is 0). Same-named modules at the
  same path share one. `ModuleScope::add_item` binds each name that an item binds:
  * `use a::b::c;` binds `c`, `use a::{self, d as e};` binds `a` and `e`, as a
    `Binding::Import { path, anchor }`, whose `PathAnchor` is `Rooted` for a tree that starts with
    `::` or `crate`, `Relative` for one that starts with `self` or `super`, and `Unanchored`
    otherwise. A rename to `_` and a glob bind nothing, except that `use super::*;` sets
    `inherits_parent`.
  * A fn, struct, enum, union, trait, type alias, const, static or module is `Binding::Declared`.
  * A name bound to two different bindings is `Binding::Ambiguous`.
* `names_same_type(scope, left, right)`: whether two type paths name the same type. A one-segment
  path that names no struct or enum of the file is resolved through the file's `use` items first,
  and then both must be unqualified or have the same qualifier, or both be names of `Self`. Unlike
  an exact match, an unqualified path never matches a qualified one, so a declared `Error` isn't
  `anyhow::Error` or `db::Error`. It decides whether an explicit conversion's error is of the target
  type already, and whether an `as` target or a head names a conversion's target type, a helper's
  error type or `anyhow::Error`.
* The `From` conversions between error types.

A conversion comes from either of two declarations:

* `impl From<S> for T` whose `from` fn's tail and `return` expressions all build variants of `T`
  (`Self::Invalid(error)`, `T::Incomplete`, through blocks, `if` and `match`) converts `S` into
  those variants. If some branch isn't a variant of `T`, such as a helper call, the conversion's
  variants are unknown. An impl whose `S` is a type parameter is ignored.
* A variant `V` of an enum `T` with a `#[from]` field of type `S` converts `S` into `T::V`.

`convert(source_type, target)` looks them up: the variants that converting an error of `source_type`
into `target` builds. Sources match by last segment, and by qualifier when both are qualified, so
`std::io::Error` matches a `#[from] io::Error`. It is `None` when no conversion matches or the match
has unknown variants.

### Body scan

`BodyScanner` implements `syn::visit::Visit` and walks the scanned block once. `body::scan` returns
its `BodyFacts`. Paths are normalized with the fn's scope, and helpers are resolved through the
`FileIndex`.

#### Scopes and facts

The scanner keeps a stack of `NestedScope`s. Closures, async blocks, `try` blocks and the bodies of
generator macros push one, with its `NestedScopeKind` (`Closure`, `AsyncBlock`, `TryBlock` or
`Generator`), since a `?` inside them belongs to their value, not to the fn. A scope also records
whether its value is an `Option`: a closure whose return type is an `Option`, a closure passed to
one of `OPTION_CLOSURE_METHODS` (`.filter_map(..)`), or a closure or block whose value or a
`return` value is `Some(..)` or `None`. Nested items aren't entered at all (`visit_item` doesn't
recurse).

A second counter, `literal_error_nesting`, counts the scopes whose literal errors don't set
`has_literal_error`: every nested scope, and the in-place scopes that the scan runs at the fn's
depth other than a closure that a call runs in place at an error site: the awaited async blocks of
`classify_in_place_async`, the async futures of `try_join!` and `timeout(..)`, and the in-place
scopes bound with `let` of `classify_in_place_binding`. A closure that a call runs in place at an
error site counts nothing.

A closure that a call runs in place (see [Values that leave the fn](#values-that-leave-the-fn)) is
the exception. When `classify_fallible` classifies the call in a return position,
`classify_in_place_closure` visits the closure's body a second time, at the call's depth, so its
`?`, `return` and anyhow-macro sites are the fn's. While it visits and classifies the body,
`in_place_return_site` holds the call's site, which `return_site` gives in place of `Tail`. So
`visit_expr_return` classifies the closure's `return` values there, as the closure's value is, and
so does match-forwarding for the `Err(binding)` arms it handles, including an arm that passes the
error through a helper (`Err(e) => Err(classify(e))`). A `?` after the call converts them, as it
converts the errors that `wrap_binding` records. `with_nested_scope` clears it, so a `return` in a
nested closure stays that closure's. The names that the closure's parameters bind hide the outer
bindings of these names meanwhile, so `r?` on a parameter `r` isn't taken as a forward of an earlier
`let r = load()`, and the bindings come back afterwards. Every closure's parameters do so, in the
walk's own visit too, and so do the names that a `for` pattern, a `match` arm or an `if let` binds
while their bodies are visited. The walk's own visit of the closure still counts it as a nested
scope, so the closure's callees are nested callees too, and a closure in any other position stays
nested. An async block that the fn awaits directly, `async { .. }.await`, is handled the same way by
`classify_in_place_async`, and so is the async block of `timeout(d, async { .. }).await??`. An
in-place scope bound with `let`, `let r = async { .. }.await;`, `let r = (|| ..)();` or
`let r = inner(1);` of a `let` closure `inner`, is run in place too when its value leaves the fn
later. `visit_block` looks ahead in the statements after the `let` with `binding_exit_site`: the
first `r?` gives its `Try` site, and a `return r` or a tail `r` gives `return_site`, each under the
error adaptors other than `.map_err(..)` (`peel_forwarding_adaptors`) and outside nested scopes. A
later binding of `r` hides it from the look-ahead: `BindingExitFinder` stops at a `let` that binds
`r` again, after its initializer, and skips the `if let`, `while let` and `for` bodies and the
`match` arms whose patterns bind `r`, except that a `let` that passes `r` on under those adaptors
(`passes_binding_on`), such as `let r = r.context(..);`, continues it. It records the site in
`in_place_let_sites` by the `let`'s position, and `visit_local` classifies the initializer there,
records the `let` in `in_place_lets`, and puts `r` in `in_place_bindings`, so that
`classify_fallible` records nothing for `r`, under the same adaptors, such as `r.context(..)`.
`bind_local` puts the `r` of a `let` that passes it on in `in_place_bindings` too. A binding whose
value doesn't leave, such as one only logged, keeps the scope nested, and so does one whose value
leaves only through `r.map_err(f)`, which maps the scope's errors: `r.map_err(f)?` is then
classified like the inline `async { .. }.await.map_err(f)?`. A `let` closure's call whose value
leaves under `.context(..)` or `.with_context(..)` (`has_context_adaptor`), also through a `let`
that passes it on, keeps the closure nested too, and `r` stays a call binding of its `tail_callee`,
like the inline `inner(1).context(..)?`. A plain block bound to a name that can't be assigned again
(`binds_plain_block`: an unlabeled or `unsafe` block, no `mut`, no `ref`, no `else`), as in
`let r = { .. load(key) };`, takes the same look-ahead with the context rejection of a `let`
closure's call, so its `?` sites and `return`s, which the walk's own visit already records at the
fn's depth, stay the fn's, and `classify_in_place_binding` classifies its tail at the exit through
`classify_block_value`, with the block's `let`s bound again. It is checked outside the let chain of
`visit_stmts`, since `&&` ends a `let` in a chain, so a `let mut` in-place scope keeps its
look-ahead. Visiting a body twice records nothing twice that matters: the comparison dedups
obligations by `ObligationKey`, the facts other than `obligations` are sets, `forwarded_sites` is
checked before an anyhow macro is recorded, the opaque sites are merged by position, and the
bindings are recomputed. They come out the same unless the closure shadows a binding it used
earlier: a tail closure is visited a second time after the walk has seen its `let`s, so the earlier
use resolves to the shadowing binding (see [Known limits](#known-limits)). An in-place closure at
the tail of another one in a return position is visited twice per visit of the outer one, so the
visits grow exponentially with the nesting depth of in-place closures in return positions. Real code
nests one or two.

The closures and async blocks passed to a call whose error leaves the fn, and the closure or async
block that a traced spawned task runs, are unwrapped the same way (see [Closures passed to
calls](#closures-passed-to-calls) and [Spawned tasks](#spawned-tasks)). `scan` first indexes every
closure and async block of the body by position (`ScopeIndexer` into `scope_index`), by a closure's
first `|` and an async block's `async`, outside nested items and macro bodies, so that a `Callee`
names the scopes it is passed by position (`passed_scopes`) and a binding stores no syntax.
`unwrap_scope` visits one at depth 0 only: inside a nested scope the walk's own visit records its
callees as nested callees already, so an unwrapped closure inside an unwrapped closure costs one
more visit, not twice as many. `unwrapping` holds the scopes being unwrapped, so a closure that
names itself through a shadowed `let` binding is visited once.

`BodyFacts` holds:

* `obligations`: what the section must document, each with its position. They are recorded only at
  depth 0.
* `opaque_sites`: every [opaque site](#opaque-sites), at every depth, in position order, for
  [`errors-doc-opaque`](#errors-doc-opaque). Each has its position, a description for messages, and
  its innermost `NestedScopeKind`, or none at depth 0.
* `nested_callees`: the callee of every obligation that would be recorded inside a nested scope,
  such as the `register` of a `tokio::spawn(async move { this.register().await? })` that the fn
  doesn't await, the callee of every [possibly recursive](#callees) call, and each callable
  parameter that the body hands to a spawn fn by name. They only keep `Forwarded from calls`
  bullets from going stale.
* `nested_builders`: the builder of every `ReturnedFrom` that would be recorded inside a nested
  scope, such as the `on_missing` of a `tokio::spawn(async move { Err(on_missing()) })`. They only
  keep builder bullets from going stale.
* `mentions`: every expression path, call path, method path (qualified by its builder type, see
  [Query builders](#query-builders)) and struct-literal path, at any depth, other than the data
  mentions, plus `into_iter` and `next` for every `for` loop, the path of every macro that is a
  callee (see [Macros](#macros)), such as `write!`, and every identifier of an unparsed macro.
  Patterns are never mentions (`visit_pat` doesn't recurse), so an `Err(Error::X) =>` arm doesn't
  count as returning `Error::X`.
* `data_mentions`: every expression, call or struct-literal path that is data of a constructor, at
  any depth, in position order, one per position, as a `DataMention` with the primary spellings of
  the constructors around it, outermost first. `visit_expr_call` and `visit_expr_struct` start the
  walk, `record_constructor_data`, at a constructor call (`constructor_call`, which leaves out the
  conversions `conversion_call_operand` peels, such as `Box::new(x)`) or a struct literal that isn't
  itself data. The walk follows the value positions of the arguments and fields the way
  `classify_error` reads an error: conversions, references, `Ok`, `Some` and `Err`, an
  argument-less `.clone()`, block tails, `if` branches and `match` arms. A nested constructor is
  data, and its own arguments are data of both. Anything else ends the walk, such as a helper or
  method call, a macro, a closure, an async block, `?`, `return` or an operator. It marks each data
  path's position in `data_constructors` with the constructors around it, and `record_path_mention`
  turns a visited path at a marked position into a data mention, and any other into a mention.

`BodyFacts::is_infallible` is true when the body has no obligation, no literal error
(`has_literal_error`, an error built in place as a literal or a message, recorded outside the scopes
that `literal_error_nesting` counts), no opaque site at depth 0 (`has_own_depth_opaque_site`), which
is what [`errors-doc-opaque`](#errors-doc-opaque) counts as the fn's own depth, and no call of a
`let` binding of a fn path (`fn_path_binding_calls`). Depth 0 holds the body and the scopes it runs
there: the closures it runs in place, the `let` closures it calls by name in a return position, the
async blocks it awaits directly, the closures passed to a call in a return position and what a
traced task runs.

The hooks that drive classification:

* `visit_expr_try` classifies its operand as a `Try` site.
* `visit_expr_return` classifies its value as a `Tail` site, and so is the fn block's value: its
  tail expression, or a brace-delimited macro without `;` at its end (a tail `select! { .. }`).
* `visit_expr_closure` and `visit_expr_async` also classify the closure's value as a tail site,
  which only records nested callees.
* `visit_expr_match` and `visit_expr_if` apply [match-forwarding](#match-forwarding), looking
  through `&&` let-chains.
* `visit_local` records [`let` bindings](#bindings), and `visit_expr_assign` records an assignment
  (`record_assignment`): it keeps a query builder binding across `query = query.bind(..)`, and a
  call binding assigned a call of the same callee with an equal adaptor and no passed closure
  (`CallBinding::is_same_call`), such as the `r = attempt();` of a retry loop, and otherwise ends
  the closure, error, call and sink bindings of the name and untraces a spawned task's handle, so
  the name's later sites are opaque.
* `visit_macro` dispatches to [macro handling](#macros).

These hooks run at every depth, so nested scopes record their nested callees and their opaque sites,
and their obligations are dropped there.

#### Obligations and spellings

`ObligationKind` has six kinds:

* `Direct { error, mapping }`: the body constructs `error`, or a traced task fails with it, and
  returns it. `mapping` is `Mapping::Converted { target }` for an explicit conversion, such as
  `Err(X::V.into())`, that no `From` conversion of the file respells and whose error isn't of the
  target type already, `Mapping::Into { errors }` for an explicit mapping into `errors`, such as the
  join error of `handle.await.map_err(Error::TaskJoin)` or an error that a closure passed to
  `retry(..).map_err(Error::Retry)` builds, `Mapping::Several { built, has_unnamed }` for a mapping
  with more than one target (see [Helper and pass-through
  resolution](#helper-and-pass-through-resolution)), and `Mapping::Unchanged` otherwise. It is never
  `Mapping::Context`: a context maps a `Direct` error into `anyhow::Error` outside an `anyhow` fn,
  and leaves it unchanged inside one (`context_mapping`).
* `Forward { callee, mapping }`: the body propagates `callee`'s error, `Unchanged` up to an
  implicit `From`, `Converted { target }` by an explicit conversion (`.map_err(Into::into)`,
  `X::from`, `Box::new`, `|e| e.into()`, `Err(e) => Err(e.into())`), or wrapped in an anyhow
  `Context` (`.context(..)`, `.with_context(..)`, `Err(e.context(..))`, `Err(e).context(..)`,
  `Err(anyhow!(e))`, `bail!(e)`), or mapped in `Several { built, has_unnamed }` ways by a mapper
  with more than one target: the errors `built` that it builds, and, if `has_unnamed` is set,
  errors that the scan can't name, such as the error passed on or converted. `target` is the fn's
  own error type for `Into::into`, `From::from`, `Box::new` and `.into()`, `X` for `X::from`, and
  `None` when the own error type isn't a plain path.
* `Either { callee, errors }`: the body maps `callee`'s error into `errors`, with `.map_err(..)`,
  an `Err(e) => Err(E::V(e))` arm or `.or_else(|e| Err(E::V(e)))`, by a mapper with one target, so
  `errors` names one error. The mapper's own spelling of each error is the primary one, before a
  `From` respelling. `ObligationKind::mapped_errors` gives the errors that a callee's error is
  mapped into: an `Either`'s errors and the `built` errors of a `Forward` mapped `Several` ways.
* `EitherUnknown { callee, mapper }`: the body maps `callee`'s error with a mapper the scan can't
  resolve. `mapper` describes it for the message.
* `HelperError { helper, error_type }`: the body returns an error that `helper` builds, and the scan
  can't resolve which. A helper returns an error, not a `Result`, so it can't fail and is never a
  callee: `callee()` is [`None`] for it, as for `Direct`. `error_type` is the fn's own error type
  when the call is converted, or else the return type of the helper fns of the file, if they agree.
* `ReturnedFrom { builder, error_type, mapping }`: the body returns an error that `builder` builds,
  a callable whose body the scan can't read (`unread_builder`): a callable parameter, a `Local`
  `CalleePath`, or a fn path that the file doesn't declare. It has no errors, no built errors and
  no callee. `error_type` is the fn's own error type at an own return site without a conversion
  (`is_own_return_site`: not a `?`, outside nested scopes and scopes being unwrapped, with no
  `exit_adaptor`), or else the declared output type of a callable parameter
  (`callable_param_error_type`: the one plain type path that every `Fn*` or `AsyncFn*` output of its
  bounds agrees on, naming no type parameter of the fn, as `pass_through::output_type_path` reads
  it), or `None`. `mapping` is the explicit conversion of the built value, unless the error is of
  its target type already, and an `exit_adaptor` maps it as it maps a `Direct` (`exit_mapping`).

`error` and `callee` are `Spellings`: the paths that may document them, the primary one (used in
messages) first, plus the error type of the value when the expression names it.

* A variant, also one built around other values, such as
  `Err(CacheError::Internal(InternalError::X))`, is spelled as itself, `CacheError::Internal`, with
  error type `CacheError`: `classify_constructor` never reads a variant's arguments.
* A constructor call `T::ctor(..)` of a constructor fn that the file declares, such as
  `Error::not_found(id)`, is spelled `T`, then `T::Ctor`, then `T::ctor`, with error type `T`. One
  of another file is a `ReturnedFrom` in a building position, as [Error
  expressions](#error-expressions) describes, and keeps these spellings elsewhere, such as in a
  mapper or a `let f = T::ctor;` binding. `constructor_spellings` spells both kinds of call, for
  `classify_constructor` and for the data walk below, and `struct_literal_spellings` spells a struct
  literal. So `` [`serde::de::Error::custom`] `` documents
  `D::Error::custom(..)`.
* A method at the end of a chain, `collection.find(filter).with_options(options).await?`, is spelled
  as the last method first, then the chain's earlier method calls. The call at the chain's root is
  not a spelling, so `SpiderClient::builder(e).connect()?` forwards `connect`, which ``
  [`SpiderClient::builder`] `` doesn't document.
* anyhow errors have the error type `anyhow::Error`.

Positions:

* `?` obligations and opaque sites are at the `?` token. A multi-line chain then points at the line
  with `.await?`, which is where a trailing suppression goes. An own-line suppression above the
  statement covers it too.
* `Err(..)` is at the `Err` identifier, and the obligations of `.ok_or(..)` and `.ok_or_else(..)` at
  the method name. Their opaque sites in a return position are at the start of the returned
  expression, as other tail opaque sites are, so a trailing suppression on the line where the value
  starts confirms them.
* Tail and `return` forwards are at the callee's last path segment or method name.
* Macros are at the macro path's first segment.

#### Bindings

`visit_local` visits the initializer first, then records the bindings with `bind_local`:
`let ident = <init>` bindings, a later one of a name replacing an earlier one, so `let r = r?;`
classifies `r?` with the earlier binding of `r`. Every name of the pattern also gets an origin in
`value_origins`, for the messages of opaque sites, and a name that another pattern binds loses its
earlier bindings. The bindings last until the enclosing block ends: `visit_block` keeps the
bindings that its own `let`s replaced (`block_replaced_bindings`) and restores them when it ends,
so a `let` inside a nested block, an `if` body, a closure or an async block doesn't leak into the
rest of the fn. Since the initializer has been visited, and its blocks' bindings restored, before
`bind_local` classifies it, `visit_local` binds the `let`s of the blocks around the initializer's
value, or around the value of the closure it is, again (`bind_value_lets`), and restores them
afterwards; a name that the `let` itself binds keeps, as its replaced binding, the one from before
the statement:

* A closure (`let to_status = |e| ..;`), also behind the future wrappers that
  `peel_borrowed_future_wrappers` peels (`let c = Box::new(|| load());`), keeps its position, for
  unwrapping it when it is called or passed by name to a call, and four summaries: the errors its
  body classifies to (`error_set`), with its parameters hidden (`with_bound_names`) and the `let`s
  around its value bound again (`with_value_bindings`), for use, when they are all built
  (`ErrorSet::is_built`), as an error factory; the errors of its value and its `return` values
  (`mapper_error_set`, `outcome_errors` over `closure_outcome_leaves`), with the same bindings, for
  use as a mapper; the callee of its value, for a call of the
  closure; the errors that its value returns directly (`value_errors`), when they all resolve; and
  the explicit conversion that its body is (`conversion`), for a call of it as an error factory.
  The callee comes from `callee_of`, which peels the error adaptors (see [Callees](#callees)), so
  `let create = |d| create_dir_all(d).context(..);` keeps `create_dir_all`. A call of a closure
  without a callee, such as `internal(..)` after
  `let internal = |reason| Err(Error::Internal { reason });`, returns its `value_errors` as `Direct`
  errors at the call's site.
* A type's constructor fn path (`let to_error = DecodeError::new;`, `constructor_path_binding`): a
  path without a qualified self type that `is_type_constructor_path` accepts, the test that
  `classify_constructor` uses for `T::ctor(..)`, other than a conversion fn (`is_conversion_fn`), is
  a `ClosureBinding` of kind `ClosureBindingKind::ConstructorPath`, checked before
  `fn_path_binding`. It has no closure position, so `called_let_closure` never unwraps it; its
  `error_set` and `mapper_error_set` are `classify_constructor`'s for an argument-less call; and its
  callees are `path_callee`'s. So it builds, maps and forwards as `|e| DecodeError::new(e)` does.
  `task_source` gives a `TaskSource::Call` of its callee, since it has no scope for a
  `TaskSource::Scope`, and `with_passed_scopes` passes it as no scope. A plain name bound to such a
  binding clones it. `facts.closure_names` doesn't get it.
* A value that is always `Ok(..)` (`is_always_ok`: an `Ok(..)` call, a block whose tail is one, or
  an `if` with an `else` or a `match` whose every branch is one or diverges, with at least one that
  is), bound to a name that can't be assigned again (`is_immutable_ident`) without an `else`, goes
  in `in_place_bindings`, so its uses record nothing, as the uses of an in-place scope's binding do.
* An operator expression (`is_operator_expr`: a binary one, or `-x` or `!x` of anything but a
  literal) bound the same way goes in `operator_bindings`, for [Error
  expressions](#error-expressions).
* The result of a traced task (`joined_task`), as in `let r = handle.await.expect(..);` or
  `let r = handle.await?;`, read before `take_bindings` so that `let h = h.await.unwrap();` still
  sees the handle, is bound by `bind_task_result`, after the spawn bindings: a scope in
  `scope_result_bindings` (`ScopeResult`, with the result's adaptor), whose name `joined_task` then
  reads as the task's result, so aliases and an adaptor at the use compose; a call in
  `call_bindings`, with the result's adaptor composed over the call's own, so `match r { .. }` and
  aliases work as for any call binding; an unknown task nothing.
* A spawn (`let handle = tokio::spawn(..);`), also behind future wrappers
  (`let handle = Box::pin(tokio::spawn(..));`, `peel_future_wrappers`), keeps a `SpawnedTask`: the
  `TaskSource` of what it runs, as `task_source` finds it, when `spawn_task_arg` traces the call
  (one argument), and none otherwise. An awaited or joined traced binding is classified as in
  [Spawned tasks](#spawned-tasks), and an untraced one is an error-shaped opaque site, as an awaited
  untraced spawn is.
* A query builder keeps the builder's type.
* An error constructor (`let e = Error::B;`) keeps its errors, so `return Err(e)` returns
  `Error::B`. So does a call of an error-building helper that resolves to errors, such as
  `let error = invalid(path);`. A call of an error factory, such as `let error = too_large();`,
  keeps its errors and is a call binding too, as a constructor fn's call below is, since the
  factory's value may be a constructor call that returns a `Result`, as in
  `let open = || Store::open(p);`. A call of a helper that doesn't resolve, such as
  `let error = self.error_here(kind);`, keeps the helper and its error type in
  `helper_error_bindings`, so `Err(error)` is that helper's `HelperError`, and is a call binding
  too, since the helper may return a `Result`. A call of a builder whose body the scan can't read,
  such as `let error = errors::too_large(9);` or `let e = Status::internal(..);`, also goes in
  `unread_builder_bindings`, so `Err(error)` is a `ReturnedFrom`. The entry sits beside the
  `error_bindings` or `helper_error_bindings` one, which a `.map_err(|_| e)` mapper still reads, and
  is dropped with the name's other bindings when the name is rebound, shadowed or assigned. A call
  of a constructor fn of a type, such as `let handle = Handle::new(..);`, is also a call binding,
  since the scan can't tell an error built in place from a `Result`, so a tail `handle` forwards
  `Handle::new`.
* A future wrapper (`future_wrapper_operand`) around the name's own binding, as in
  `let fut = std::pin::pin!(fut);`, unless the `let` has an `else`, keeps the task that the name is
  a handle of, traced or not, the call that the name is bound to, or the callable parameter of that
  name (`rewrapped_binding`). They are read before `take_bindings` drops the name's earlier
  bindings and `value_origins` shadows the parameter.
* Any other future wrapper, also under an `.await`, unless the `let` has an `else` or the wrapper is
  a conversion (`Box::new(..)`) of anything but a closure or an async block of the body, is bound as
  the future it wraps, and the branch comes before the error constructors: `Box::pin(..)` has an
  UpperCamelCase qualifier, so `is_error_constructor` would take
  `let f = Box::pin(PreparedChild::create(s));` and `let r = Box::pin(check()).await;` as building
  an error, and bind the call without its adaptor. A wrapper around a call, a call binding or a
  callable parameter records the call binding below, through `let_call_binding`, which takes the
  initializer as a future (`callee_in`, see [Callees](#callees)), or through the alias case, which
  peels them (`peel_future_wrappers`), so `let g = Box::pin(f);` keeps `f`'s binding. A wrapper
  around an async block of the body (`wrapped_future` gives none), `Box::new(..)` included, binds no
  call, so `f.await?` is an opaque site of the value's origin, as for `let f = async { .. };`. A
  wrapper around a closure of the body is the closure binding above. The binding of an initializer
  that is a wrapper method under error adaptors and that isn't awaited, as in `let s = x.boxed();`,
  keeps a second binding, of the method's own call, in `CallBinding::unawaited`
  (`with_unawaited_binding`), since a same-named method of the fn's own may be called. A use
  resolves it (`CallBinding::resolve`): one that runs the name as a future, such as `s.await?`, a
  `try_join!` future or a spawned task, gets the wrapped call, and any other, such as `s?` or
  `match s { .. }`, gets the method's call, as without the wrapper. Any other `Box::new(..)` takes
  the paths below, which see through it as a conversion: the error constructor and helper cases keep
  `let e = Box::new(Error::A);` an error binding, and the call binding of
  `let f = Box::new(load());` names `load` through `callee_of`.
* Any other call or method call (`let result = run().await;`), unless the `let` has an `else`, keeps
  its callee, so `result` or `result?` in a return position forwards `run`. The callee comes from
  `callee_of` too, so `let result = run().context(..);` keeps `run`. The binding (a `CallBinding`)
  also keeps the call's outermost error adaptor after the pass-through methods (`bound_adaptor`): a
  `.map_err(f)` with its `Mapper`, or a context. A use of the binding records the forward mapped as
  the adaptor maps it (`record_bound_forward`), so `let r = run().map_err(Error::Io); r?` needs
  ``as [`Error::Io`]``, as `run().map_err(Error::Io)?` does. So do the `match` and `if let` bindings
  below, `err_binding_calls` entries included. An adaptor at the use, as in `r.map_err(Error::Io)?`
  or `r.context(..)?` on a call binding `r`, maps the bound call. A type annotation
  (`let result: Result<u8, Error> = run();`) keeps it the same way, except for a sink call such as
  `.collect()`, whose errors come from its items, which stays unbound and so an opaque site. An
  alias of a call binding (`let other = result;`) keeps the call's binding too. `bound_adaptor` and
  `bound_call` see through future wrappers, a wrapper method only in a future, and `bound_call`
  peels error adaptors both around and inside them, so
  `let f = Box::pin(run().map_err(Error::Io)); f.await?`, `Box::pin(f).await?` and
  `Box::pin(f.map_err(Error::Io)).await?` map and forward as without the wrapper, and
  `scrutinee_binding` falls back to `bound_call` for a scrutinee whose callee `callee_of` can't
  name, such as `match Box::pin(f).await { .. }` or, without a wrapper,
  `match f.map_err(Error::Io) { .. }`, with the scrutinee's own adaptor composed around the
  binding's. A binding of a sink call without an annotation keeps the sink's callee, but
  `sink_bindings` records it, so neither an alias of it nor a `match` or `if let` on it
  (`forwarding_scrutinee`) takes the binding over.
* A `match` on a call whose arms all diverge (`return`, `break`, `continue`, a `panic!`-like macro
  or `bail!`, or a block that ends with one) but those that return their binding unchanged
  (`kept_binding_match_call`): an `r => r` arm whose name binds the whole value
  (`whole_value_binding`) keeps the call's callee as a call binding, and an `Err(e) => e` arm keeps
  it as an `err_binding_calls` entry of the name. An earlier arm without a guard that takes every
  error (`catches_every_error`: `Err(_)`, `Err(..)`, `Err(e)` or `Err(e @ _)`) leaves only `Ok`
  values to the kept arm, so the `match` keeps nothing.
* The `Ok(r)` of a `match` arm, an `if let` or a `while let` on a timeout (`timed_out_result`): when
  the scrutinee runs a future under a timeout (`timed_out_future`), and the future, after its
  wrappers and references, is no task handle, which a timeout's `Ok` would hold the join result of,
  and `task_source` traces it, `pattern_bound_names` attaches the source to the name
  (`BoundName::task_result`), and `with_bound_names` binds it with `bind_task_result` after hiding
  the earlier bindings. So `classify_match_value`, `visit_expr_match`, `visit_expr_if`, the `if` of
  `classify_fallible_value` and `visit_expr_while` all see it. A `let`'s pattern ignores it.
* The name of a `match` arm that binds the whole matched value (`whole_value_binding`: `r`, also
  `mut`, `ref` or under a guard, and `r @ <subpattern>` unless the subpattern matches only `Ok`
  values, `is_ok_only_pattern`), on a call or a call binding that `scrutinee_binding` names:
  `arm_bound_names` attaches the scrutinee's `CallBinding` to the name (`BoundName::call_binding`),
  unless an earlier arm `catches_every_error`, and `with_bound_names` inserts it in
  `call_bindings` after hiding the earlier bindings. The binding is computed before they are
  hidden, so `match r { r => .. }` binds the outer `r`'s call. Both `classify_match_value` and
  `visit_expr_match` use `arm_bound_names`, so every use of the name takes the paths of a `let`
  binding of the call: `classify_fallible_value`'s path branch, `bound_call`, the adaptor at the
  use, aliases, reassignment and shadowing by a `let` in the arm. The names of an `if let` or a
  `while let` get none.
* A `let Err(e) = call() else { .. };` puts `e` in `err_binding_calls` with the call's callee. An
  entry records whether it comes from an `Err(e)` arm of a `match` or an `if let` on the call
  (`ErrBinding::is_arm`), the only binding a [pass-through
  helper](#helper-and-pass-through-resolution) may be given.

A binding stores only these summaries, computed when the `let` is visited, never syntax.

#### Return positions

An `Err(..)` is a `Direct` obligation only in a return position, where its value leaves the fn:

* The fn's value, a `return` value, and the operand of `?`.
* Inside any of them: a block's tail, an `if` or `else` branch's tail, a `match` arm, a `select!`
  arm body, and an argument of a value method that may return it (`.map_or(Err(..), ..)`,
  `.unwrap_or_else(|| Err(..))`).
* The value and the `return` values of a closure that a call in a return position runs in place,
  such as the closure of `std::thread::scope(..)` (see [Values that leave the
  fn](#values-that-leave-the-fn)), of a closure or async block passed to such a call (see [Closures
  passed to calls](#closures-passed-to-calls)), and of what a traced task runs (see [Spawned
  tasks](#spawned-tasks)).

So `tx.send(Err(Error::Cancelled))`, `results.push(Err(..))`, `value == Err(..)` and `assert_eq!(r,
Err(..))` record nothing. The same walk classifies the calls in return positions, so one rule,
`classify_fallible(expr, site)`, covers every value that leaves the fn.

#### Error expressions

`classify_error(expr)` gives the errors an expression builds. It first peels parentheses, `.await`,
`.into()`, `Into::into(x)`, `From::from(x)`, `X::from(x)` and `Box::new(x)`. Its result is a set of
errors, plus two flags: an unknown branch (a helper or mapper it can't resolve) and a value branch
(something it can't name as an error, such as a variable).

* A path whose last segment is UpperCamelCase (`Error::Stopped`): that path.
* A call whose callee's last segment is UpperCamelCase (`Error::Io(e)`): the callee, with a wrapped
  variant spelled as above.
* A struct literal (`Error::Invalid { .. }`): its path.
* A call `T::ctor(..)` with an UpperCamelCase `T` that isn't a name of `Self`, and a lower-case
  `ctor` (`Status::internal(..)`): the type `T`.
* `anyhow!(..)`, `anyhow::anyhow!(..)` or `format_err!(..)`: `anyhow::Error`.
* `if`, `match` and blocks: the union of the branches' tails.
* A call of a lower-case fn path (`unsupported_type_error()`, `Self::to_status(..)`): a
  [helper](#helper-and-pass-through-resolution), resolved by the `HelperMode` that the caller
  passes. A method call on `self` is resolved as `Self::to_status` only by a mapper. Unresolved, it
  is unknown, and so is any other method call or a call of something other than a path.
  `helper_callee` also takes a method call on a call binding, a parameter or a field of `self`
  (`Err(reader.corrupt(..))`) as a helper call, unless the method is a conversion, an error adaptor
  or a value method (`is_error_building_method_call`).
* A variable bound to an error constructor or a resolved helper: that binding's errors. A variable
  bound to an unresolved helper (`helper_error_bindings`): unknown.
* `x.clone()`: the errors of `x` if all of `x`'s branches are errors, and unknown otherwise, like
  any other method call, so `Err(self.err.clone())` is an opaque site.
* A literal or a message built in place (`()`, a literal such as `false`, `-1` or a string,
  `format!(..)`, or `.to_owned()` or `.to_string()` of one, after peeling conversions,
  `is_literal_or_message`): no error and no value, so it records no obligation or site, only
  `has_literal_error`.
* Anything else (a variable, a field): a value.

An `Err(arg)` in a return position then records:

* For an `arg` that is, after conversions and `.clone()`, an `err_binding_calls` name (an
  `Err(e)` pattern of a call in an enclosing arm or `if let`, a `let`-`else`, or a kept-binding
  `match`): a `Forward` of that callee. For a method of such a name, an `Either { callee,
  [anyhow::Error] }` under `.context(..)` or `.with_context(..)`, and an `EitherUnknown` for any
  other method (`Err(e.in_archive(..))`).
* `Direct` for each error of `classify_error(arg)`, [converted](#conversions) when `arg` is
  converted or the site is a `?`.
* For a helper call given such a name (`Err(classify(e))`, `Err(self.classify(chunk, e).await)`),
  what `record_err_helper_call` records: a pass-through helper forwards the call and returns its
  built errors directly, and any other helper maps the call's error, as described next.
* A `ReturnedFrom` (`record_returned_from`) for an `arg` that `unread_builder` takes, after
  conversions, `.await`, parentheses and `.clone()`, as a call of a builder whose body the scan
  can't read, or as a name of `unread_builder_bindings`. `unread_builder_path` takes a callable
  parameter that no binding shadows (`callable_param_callee`), and a `CallForm::Path` callee whose
  last segment isn't UpperCamelCase and that the file doesn't declare (`is_declared_in_file`, by
  spelling: a free fn in scope for one segment, an `impl` or trait fn of the fn's own type for a
  name of `Self`, one owned by `T` for an UpperCamelCase `T`, and a free fn anywhere in the file for
  a module qualifier). Local bindings, `let` closures and `let` fn paths are `CallForm::Local`,
  type-parameter paths are `Generic`, and methods aren't paths, so all keep their old reading. It
  comes before `builds_own_error` and `classify_error`, so it records neither a `Direct` nor an
  opaque site, and after the `err_binding_calls` forms, so `Err(f(e))` given an `Err(e)` binding
  still maps the call's error.
* The errors of a resolved error-building helper (`Err(invalid(path))`) or of an error factory
  (`Err(too_large())`) are `Direct` too. The helper can't fail, so it is never suggested or accepted
  as a `Forwarded from calls` target. A factory whose body is a conversion
  (`let too_large = || Outer::from(Error::TooLarge);`) converts its errors as the conversion written
  in place does (`factory_conversion`).
* `Direct` of the fn's own error type (`builds_own_error`) for an `arg` that is an operator
  expression or an `operator_bindings` name, at a site that isn't a `?`, outside nested scopes and
  scopes being unwrapped, and with no `exit_adaptor`: no conversion follows, so the compiler fixes
  the value's type to the fn's error type. It is checked after the helper calls, before
  `classify_error`, which reads an operator as a value. The position goes in `forwarded_sites` and
  loses an opaque site recorded there, since the walk's own visit of a tail
  `async { Err(a + b) }.await` records the nested `Err(..)` as a site first. A fn without a named
  error type keeps the site.
* An error-shaped site in `opaque_sites` for a value branch, converted or not (`Err(error)`,
  `Err(error.into())`). An unresolved helper, or a variable bound to one, is a
  `HelperError { helper, error_type }` instead, which attributes the error to its helper, so it is
  no site.

#### Helper and pass-through resolution

Helper resolution is one level deep and same-file only, and `HelperMode` decides how a helper call
of an error expression is resolved:

* `Off`, inside a helper's body and a constructor's argument: never.
* `Builder`, for the argument of an `Err(..)` and of `.ok_or(..)`, the closure value of
  `.ok_or_else(..)`, and a `let` initializer: a `let` closure binding of that name whose
  `error_set` is built, an error factory, resolves to those errors, and any other `let` closure
  binding is unknown, since `qualified_helper` takes its name as shadowed. Otherwise,
  `builder_helper` resolves an error-building helper to its errors. Any other helper is unknown, so
  the call is a `HelperError` of the helper's return type (`helper_error_type`), or of an unknown
  type when the return type names a type parameter.
* `Mapper`, for the argument of `.map_err(..)`, a helper given an `Err(e)` binding, and the wrapping
  of `Err(E::V(e))`: a `let` closure binding of that name in the current body resolves to its
  `mapper_error_set`, and else the `helper_fns` with that last segment, narrowed by owner, resolve
  to the union of `outcome_errors` over their outcome leaves (`HelperFn::outcome_leaves`):
  `classify_error` over their tail and `return` values, without the leaves that never produce a
  value (`is_diverging`: a `return`, `break` or `continue`, a `panic!`-like or `bail!` macro, or a
  block that ends with one), where a nested helper call is unknown and a passed parameter is a
  value. So `.map_err(to_transport_error)?`, where `to_transport_error`'s body is
  `SchedulerError::Transport(..)`, maps into `SchedulerError::Transport`.

A mapper's targets are counted by `ErrorSet::target_count`: one for each error, and one for the
unknown, value and literal branches together (`ErrorSet::has_unnamed`), since a passed-on,
converted or unresolved branch has a type the scan can't name. `ErrorSet::into_mapper` turns the
set into a `Mapper`: in `Mapper` mode, more than one target is `Mapper::Several { built,
has_unnamed }`, and otherwise the resolved errors are `Mapper::Errors`, or `None` for unresolved
ones, which the caller makes `Mapper::Unknown`. `Builder` mode never counts targets, so an
`.ok_or_else(..)` closure or an error factory that builds two variants builds both.

`classify_mapper` reads a closure's values as `closure_outcome_leaves` (in `file_index.rs`, sharing
`exit_leaves` with `HelperFn::outcome_leaves`) gives them in `Mapper` mode: the leaves of its body,
then of each `return` value of its own (`ExitCollector` skips nested closures, async blocks and
items). In `Builder` mode, only the leaves of its tail count. Diverging leaves are dropped. With one
leaf left that the closure's error parameter names (`closure_error_parameter`) and that no
enclosing `match` arm binds again (`OutcomeLeaf::is_rebound`), the leaf alone decides the
conversion (`Mapper::Conversion`), the identity and a pass-through helper call, as before. So an
early `return` of another value defeats those shortcuts, and `|e| { if c { return Error::A; }
e.into() }` has two targets. Otherwise `outcome_errors` over the leaves goes through `into_mapper`.
A path mapper's final step is `classify_constructor` and `into_mapper` too.

`helper_fns` narrows the candidates by owner: an unqualified path calls the free fns that `free_fns`
finds, since an associated fn needs `Self::`, and nothing else; a path qualified by a name of `Self`
calls a fn of the scanned fn's impl or trait; a path qualified by another name calls a fn whose
owner is that name; and when no fn fits a qualified path, every fn with that name is a candidate.

`free_fns(name)` is empty when `is_local_binding(name)` holds, that is when a parameter, a name a
parameter's pattern binds (`pattern_param_names`), a `value_origins` entry or a `let` closure has
that name, and is `FileIndex::free_fns_in_scope(name, &fn_item.module_path)` otherwise. The walk
binds a `let` from its statement to the end of its block, and a `for`, `match` arm, `if let`,
`while let` or closure parameter pattern for its body (`with_bound_names`), so a lookup during the
walk sees the bindings in effect at the name. `callable_path`, `helper_fns`, `qualified_helper` and
`fn_path_binding` all read it.

The error-building and pass-through helpers need more, so that the rule never guesses which fn runs.
`qualified_helper` finds exactly one fn by location: a free fn (`HelperKind::Free`) that `free_fns`
finds for an unqualified path, or an inherent fn (`HelperKind::Inherent`) of the scanned fn's own
type called through a name of `Self`.
Trait methods, trait impl methods, `let` closures and `self.name(..)` calls never qualify. Then:

* `builder_helper`: `pass_through::plain_error_type` holds for the signature (not `async`, no const
  generic parameter, a type-path return type that names no type parameter and isn't a `Result`, an
  `Option` or a `Box`), and every outcome leaf, the values of the tail and the `return`s through
  blocks, `if` and `match` (`outcome_leaves`), classifies with `Off` to built errors only
  (`ErrorSet::is_built`).
* `pass_through_helper`: `pass_through::error_param` finds the one parameter whose type tokens equal
  the plain return type, and every outcome leaf either passes that parameter on unchanged
  (`PassThrough::passed_param`) or is built errors, with at least one leaf of the first kind. A leaf
  passes the parameter on when it is the parameter's name, a name that a top-level
  `let alias = param;` or a catch-all `alias => alias` arm of a `match` on it binds, or the variant
  that a top-level `let V(x) = param` (with or without `else`) matched, rebuilt around its binding
  (`DbError::Sql(error)` after `let DbError::Sql(error) = error else { .. };`), and no destructuring
  or other binding of the name is in scope there. `PassThrough::new` collects these bindings with
  their scopes (`RebindingCollector`): a top-level alias or destructuring of a parameter, and, as
  `RebindingKind::Shadow`, any other `let` at any depth until its block ends, and the patterns of
  `if let`, `while let`, `for` and `match` arms for their bodies, other than a catch-all arm that
  binds the name of the `match`'s own scrutinee. A `mut`, `ref` or subpattern binding is no plain
  binding (`is_plain_binding`): a `mut` parameter has no name in `param_names`, and a `mut` alias,
  destructured field or catch-all arm is a `Shadow`, since the value may be assigned or changed
  before it is returned. Conversions aren't peeled, so `error.into()` is no pass. It gives the error
  parameter's index and the built errors (`PassThroughHelper`).

A helper given a call's error is a pass-through only at the call sites of the format:
`record_err_helper_call` takes `Err(name(e))` where `e` is the binding of an `Err(e)` arm of a
`match` or an `if let` on the call (`ErrBinding::is_arm`), unconverted and at the error parameter,
and records the call's bound forward and a `Direct` for each built error. `classify_mapper` gives
`Mapper::PassThrough { built }` for `.map_err(name)` of a helper without other parameters and for
`.map_err(|e| name(e, ..))` with `e` at the error parameter, unless `e` is a `mut` binding or a
`let` of the closure's body binds it again (`closure_error_parameter`), which
`record_mapped_forward` records the same way. Any other helper given a call's error is a mapper,
recorded by `mapped_err_obligation` as an `Either` of its one target or a `Forward` mapped
`Several` ways when `Mapper` resolves it, and an `EitherUnknown` otherwise. So
`Err(e) => return Err(self.classify(chunk, e).await)` in `match insert(..).await` maps `insert` into
`classify`'s errors. `record_err_call`'s wrapping of an `Err(e)` binding and `wrap_binding` go
through `mapped_err_obligation` too.

#### Values that leave the fn

`classify_fallible(expr, site)` classifies a value at a `Try` or `Tail` site, through
`classify_fallible_value(expr, site, is_future)`, which `classify_future` calls with `is_future` set
for a future that the fn runs without a `.await` of its own: a `try_join!` future, a wrapped future
and the value of a closure that produces the futures of `try_join_all(..)` (case 11). An awaited
`expr` is a future too. It peels `.await` and parentheses, then takes the first case that applies.
An opaque site below is recorded in `opaque_sites`:

1. An async block awaited directly, `async { .. }.await`, also behind future wrappers, as in
   `Box::pin(async { .. }).await` or `std::pin::pin!(async { .. }).await` (`awaited_async_block`),
   or run by `block_on(..)`, as in `rt.block_on(async { .. })`, also behind future wrappers
   (`blocked_on_async_block`, through `run_async_block`):
   `classify_in_place_async` visits the block at the current depth, and classifies its value and
   `return` values at the same site, as for an in-place closure (case 16). Its opaque sites are at
   the fn's depth, and its literal errors don't count, since `literal_error_nesting` counts the
   block. A block behind a `pin!(..)` is an owned copy of the macro's tokens, whose spans are the
   original's, so it is visited the same way, as a `try_join!` future of case 15 is.
2. A traced task, as [Spawned tasks](#spawned-tasks) describes: its join failure under error
   adaptors (`traced_join` after `peel_join_adaptors`) is a `Direct` error of a fixed head, and its
   result under `?`, `.expect(..)` or `.unwrap()` (`joined_task`) is classified by what the task
   runs. Any other awaited `spawn(..)` or `spawn_blocking(..)`, directly or as the value of a
   closure that runs in place (`(|| Listener::spawn(a, b))().await`): an error-shaped opaque site,
   since `?` turns its join error into some variant of the fn's error type.
3. A future wrapper around anything but a closure or an async block of the body (`wrapped_future`,
   see [Future wrappers](#future-wrappers)), a wrapper method only in a future: classify the
   future it wraps, at the same site, as a future (`classify_future`), and a wrapped `.collect()`
   under the wrapper's `.await` as an awaited one, as in case 11. This comes before the
   conversions, so `Box::new(f).await?` on a call binding `f` forwards the call. Then a
   conversion (`x.into()`, `Into::into(x)`, `X::from(x)`): classify `x`. A converted value that
   isn't a call is an opaque site, so a tail `r.into()` never suggests forwarding `into`.
4. `Err(e)`: as in [Error expressions](#error-expressions). `Ok(..)` and `Some(..)` give nothing.
5. `.ok_or(e)` and `.ok_or_else(|..| e)`: a `ReturnedFrom` for an `e` of a builder whose body the
   scan can't read, as for `Err(e)`, also as the tail of an argument-less closure or as a path
   argument, after `&` (`.ok_or_else(not_found)`, `.ok_or_else(&not_found)`), which is then no
   opaque site. Otherwise, `Direct` for the errors of the argument or the closure body, also for a
   call of an error factory or a factory named as the argument (`.ok_or_else(too_large)`), and an
   error-shaped opaque site for an unknown or a value branch. An all-unknown argument or
   argument-less closure body that `helper_callee` takes as a helper call is a `HelperError` instead
   (`record_helper_error`), as for `Err(..)`. A literal closure body (`|| 0`) records nothing. The
   receiver is an `Option` and is not forwarded.
6. `.map_err(f)` on a receiver whose callee is `c`, as `callee_of` finds it after peeling the
   receiver's adaptors:
   * A conversion mapper (`Into::into`, `From::from`, `X::from`, or a closure whose body is `e`,
     `e.into()` or `X::from(e)`): `Forward(c)`.
   * A mapper that constructs errors (an UpperCamelCase path such as `Error::Wrap`, a closure whose
     body classifies to errors, or a helper or closure binding that resolves to errors): `Either {
     c, errors }` for one target, and `Forward { c, Several { built, has_unnamed } }` for more.
     Without a callee, a `Several` mapper's built errors become `Direct`, and its unnamed targets
     an error-shaped opaque site.
   * An unknown mapper: `EitherUnknown { c }`, which `record_either_unknown` records. The callee is
     named, so it is no site in `opaque_sites`, and its bullet is still required.
   * When the receiver has no callee (a variable), the errors become `Direct`, and a conversion or
     an unknown mapper is an error-shaped opaque site.
7. `.context(..)` and `.with_context(..)`: `Forward { c, Context }`, with the receiver's callee `c`
   found as in case 6, also when `c` returns an `Option`, which anyhow's `Context` is implemented
   for too: the call's bullet stands for the `None` case. Without a callee, it is an error-shaped
   opaque site.
8. `.and_then(f)`: classify the receiver and `f`, since both errors leave the fn. `f = Ok` or
   `f = Some` builds no error, so it records nothing and doesn't make the body fallible. A
   `.map_err(..)` or a context on the chain maps both sides
   (`and_then_callees`): the receiver's callees, found the same way, and the callee of `f`'s value
   or of the fn path `f`.
9. `.or_else(f)`: classify `f` only, since it replaces the receiver's error. The parameter of a
   closure `f` binds the receiver's error (`err_param_bindings`), like the binding of an
   `Err(binding)` arm of a `match` on the receiver, when the receiver is a call or a call binding
   whose callee can be named, unless a `let` of the closure's body binds the parameter's name
   again. So the pass-through `Err(e)` of
   `call().or_else(|e| if e.kind() == NotFound { Ok(()) } else { Err(e) })` forwards `call`. The
   binding holds while the closure is classified here, and, through its `ClosureContext`, while the
   visitor visits it as a nested scope. Here, the closure's parameters only get the origins of
   their values (`closure_param_origin`, "the error of" the receiver), and keep the other bindings
   of their names, as the scan always did at this depth. `f = Err` passes the receiver's error on
   too (`classify_passed_callable`), so `call().or_else(Err)` forwards `call`, and is an
   error-shaped opaque site without a callee.
10. Pass-through adaptors (`PASS_THROUGH_METHODS`): classify the receiver. A closure argument only
    adds mentions.
11. Sinks, whose errors come from the items of an iterator or stream:
    * `.try_for_each(f)`, `.try_fold(init, f)` and `.try_for_each_concurrent(n, f)`: classify the
      value of `f`, a future for `.try_for_each_concurrent(n, f)`.
    * `SINK_METHODS` and `SINK_FNS`: walk the receiver chain back past `ITEM_KEEPING_METHODS` to one
      of `ITEM_PRODUCING_METHODS`, and classify the value of its callable. In this position any
      lower-case path is a fn, so `.map(parse).collect()?` forwards `parse`. The value is a future
      for `SINK_FNS`, after `.buffered(..)` or `.buffer_unordered(..)`, and for `.then(f)` and
      `.and_then(f)`, so `try_join_all(ids.iter().map(|id| load(*id).boxed()))` forwards `load`.
    * When the walk finds no callable: an opaque site, except for an awaited `.collect()`, such as
      `body.collect().await?`, which forwards `collect`, since an iterator's `.collect()` isn't a
      future.
12. Value methods, which return a value instead of a callee's result:
    * `x.clone()` of a call or of a call binding (`forwarding_scrutinee`): classify `x`.
    * `RECEIVER_VALUE_METHODS` (`expect`, `unwrap`, `clone`, ...) may return the receiver's value:
      an opaque site. The `Result` that `handle.await.expect(..)` returns comes from the joined
      task. A method of `self` that the file defines in the scanned fn's own impl or trait
      (`is_own_method_call`), such as a parser's `self.expect(b':')`, is no value method, here and
      in `callee_of`, and forwards as any method call does.
    * `ARGUMENT_VALUE_METHODS` (`map_or`, `unwrap_or_else`, ...) may return an argument: each
      argument, or a closure's body, is classified at the same site. The parameter of the first
      closure of `.map_or_else(..)` binds the receiver's error, and a first argument `Err` passes
      it on, as for `.or_else(f)` in case 9. An argument `Ok` or `Some` records nothing, as in case
      8.
13. An inner `?`, the outer `?` of `y??`, or a `y?` at a `Tail` site, such as a tail or `return`
    value `handle.await.map_err(Error::Join)?`, whose value is the `Result` inside `y`: when the
    call at the root of `y`'s chain, also behind future wrappers (`chain_root`), ends in `timeout`
    or `timeout_at`, `Forward` of its future's callee, or an async block future, also behind future
    wrappers (`run_async_block`), run in place as in case 1. A traced task is classified in case
    2. Otherwise (an untraced `JoinHandle`, a channel reply, a call that returns a nested `Result`),
       an opaque site, at the `?` of `y??` or at the start of a returned `y?`. Its origin names the
       task when `y`, under error adaptors, is an awaited task. A `y` that is an `Err(..)` call,
       under conversions and error adaptors, is no site: the inner `?` always returns its error,
       which that `?` classifies, so `Err(e)?` in a return position leaves no `Result` to return.
14. Blocks, `if` and `match`: classify each branch's value at the same site, with the names that an
    arm's or an `if let`'s pattern binds hiding their outer bindings. In a `match` on a call or on a
    call binding whose callee can be named, the name of an arm that binds the whole value is bound
    to that call while its body is classified and visited (`arm_bound_names`, see
    [Bindings](#bindings)), so `r => r` in a return position forwards the call, as
    `r => r.map_err(f)?` does at its `?`, unless an earlier arm takes every error, as
    `catches_every_error` decides. A block's value is classified with its own top-level `let`s
    bound again by `bind_block_lets`, and the bindings they replaced restored afterwards: the visit
    of an arm, an `if let` branch or a closure has restored the names that its pattern or its
    parameters bind, also those that a `let` of its body made, so
    `Some(e) => { let e = Error::A; Err(e) }` would otherwise classify `Err(e)` with the pattern's
    `e`. A block at a `?` or a `return` is classified before the walk visits it, so its `let`s
    would otherwise be missing: `{ let r = call(); r }?` forwards `call`. The value of a closure
    passed to a sink or an adaptor is classified the same way, through the blocks around it
    (`with_value_bindings`).
15. A macro: a `select!`'s arm bodies and a `try_join!`'s futures are classified at the same site,
    the futures as futures (`classify_future`). A `try_join!` future that is an async block, also
    behind future wrappers (`peel_future_wrappers`), runs in place, as in case 1. A `select!` or a
    `try_join!` whose tokens don't parse is an opaque site at a `?` site. A macro of the `Other`
    kind is a callee, spelled as its path with `!` (`macro_callee`), so `write!(f, "..")?` and a
    tail `writeln!(..)` are a `Forward` of `write!` and `writeln!`. `callee_of` names it too, so it
    composes with error adaptors, `match` forwarding and `let` bindings as a call does:
    `write!(..).map_err(Error::Fmt)?` is an `Either`. An anyhow macro gives nothing here, since
    `visit_macro` records it, and neither does any other macro.
16. A call that runs a closure in place: the closure called on the spot, `(|..| ..)(..)`, or the
    only argument of an `IN_PLACE_FNS` fn, such as `std::thread::scope(|scope| ..)`, unless the
    closure is `async` or its body is an `async` block (`is_async_closure`). The closure's body is
    visited at the current depth, and its value and `return` values are classified at the same site.
    A call of a `let` closure by name (`called_let_closure`) is one too, outside nested scopes, when
    the closure is in `scope_index`, doesn't return an `Option` and isn't async.
    `classify_let_closure_call` sets `exit_anchor` to the call's `?`, the `?` where a `let` binding
    of the call leaves, or the closure's name, unless an enclosing one is set, as for a closure
    passed by name, and adds the closure to `unwrapping`, so a shadowed binding that names the
    closure in its own body falls back to the `tail_callee`. It records the closure's exits once per
    `LetClosureExit` in `unwrapped_let_closures`: the closure's position with the `exit_adaptor`,
    `binding_mapping` and conversion in effect, and whether the call leaves at
    `unwrapped_value_site`, so a later call of the same closure records nothing unless it maps or
    converts the errors in another way, or may record an opaque site for a plain value that the
    earlier call dropped. The call's position goes in `let_closure_call_positions`, where
    `record_opaque` drops the sites of nested scopes: the walk's own visit of an enclosing closure
    that is unwrapped too sees the call as nested. `binding_mapping` is kept, as for any in-place
    closure, so match-forwarding maps the body's calls. `visit_stmts` takes a `let` of such a call
    as an in-place scope bound with `let`, unless its value leaves under `.context(..)` or
    `.with_context(..)`, or only a later binding of the same name leaves.
17. Any other call or method call: `Forward(callee_of(expr))`, whose passed scopes are unwrapped as
    [Closures passed to calls](#closures-passed-to-calls) describes. A call whose callee can't be
    named, such as `(self.callback)(..)`, is an opaque site. A call of a `let` binding of a fn path
    records nothing, since the check reports it.
18. A variable with a call binding: `Forward` of the bound callee. A variable with an untraced spawn
    binding: an error-shaped opaque site. A callable parameter that no local binding shadows, such
    as `fut` in `fut.await?`: `Forward` of the parameter.
19. Any other variable or field: an opaque site. An index or a dereference is an opaque site too.
20. Anything else: an opaque site at a `?` site, and nothing at a tail site, where `Ok(..)` and
    literals are the success value.

#### Callees

`callee_of` gives a call's callee path (`foo`, `Self::foo`, `module::func`), or a method call's
method path with the chain's earlier method calls as alternative spellings. An argument passed by
name is never a spelling of the call. It is `callee_in(expr, false)`: `callee_in(expr, is_future)`
takes `expr` as a future that the fn runs if `is_future` is set or it peels a `.await`, which
decides whether a wrapper method is a wrapper:

* The error adaptors are peeled first: `.map_err(..)`, `.context(..)`, `.with_context(..)` and the
  `PASS_THROUGH_METHODS`, after `.await` and parentheses. A context method is an adaptor only with
  exactly one argument, as anyhow's are (`is_context_call`, through `is_error_adaptor_call`
  everywhere an adaptor is peeled or read, and `runs_passed_scopes`): `self.context()` and
  `x.context(a, b)` are ordinary method calls, so a same-file `fn context(&self)` resolves like any
  other method. So a closure binding `|d| create_dir_all(d).context(..)` gives `create_dir_all`, not
  `context`.
* Future wrappers are transparent. For a wrapper whose future isn't a closure or an async block of
  the body (`wrapped_future`), it gives the callee of the wrapped future, taken as a future, or of
  a callable parameter it wraps, and none for any other value, so its callers fall back to
  `bound_call` or record an opaque site. A wrapper method is one only in a future, so
  `self.builder().boxed()?` gives `boxed`. So `Box::pin(PreparedChild::create(s)).await?` forwards
  `PreparedChild::create`, every caller of `callee_of` sees through wrappers, `timeout`'s future,
  `block_on`'s and the `and_then` and context callees included, and
  `Box::pin(self.walk(c)).await?` in `walk` is recursion.
* `block_on` is transparent. For a call whose path ends in `block_on`, or a method call
  `.block_on(x)`, it gives `callee_in(x, true)`. So
  `runtime.block_on(provider.provide_credentials()).context(..)?` forwards `provide_credentials`. An
  async block `x` runs in place instead (case 1 of [Values that leave the
  fn](#values-that-leave-the-fn)).
* A call that runs a closure in place (case 16 of [Values that leave the
  fn](#values-that-leave-the-fn)) is transparent too: it gives the callee of the closure's value. So
  `let r = std::thread::scope(|_| load()); r?` forwards `load`. The in-place fn itself is never a
  callee, so a bullet for `std::thread::scope` is stale, and the closure's callees are
  asked for instead.
* A call of a `let` closure binding in a return position runs the closure (case 16 of [Values that
  leave the fn](#values-that-leave-the-fn)). Elsewhere, such as under an error adaptor at the call,
  in a scrutinee or through a handled binding, it gives the callee of the closure body's tail
  (`tail_callee`). So `fetch(1).map_err(E::A)?` after `let fetch = |key| load(key);` maps `load`. A
  closure can't be named in a doc link, so the binding itself is never a callee.
* A call of a `let` binding of a fn path (`fn_path_bindings`), such as `fetch(self, a)` after
  `let fetch = Self::load;`, has no callee: `path_callee` gives none, `classify_fallible` records
  nothing for it, and a `let` of its value goes to `in_place_bindings`. `visit_expr_call` records
  each such call, at any depth, in `fn_path_binding_calls`, which the check reports, and the fn path
  among `nested_callees`, so that a bullet for it isn't stale. `fn_path_binding` takes a path whose
  last segment starts with a lowercase letter or `_`, and that is qualified or names no parameter,
  name bound by a parameter's pattern (`pattern_param_names`), `value_origins` entry or `let`
  closure, and an alias of such a binding.
* A closure or `async` block passed to a call is one of the call's `passed_scopes`
  (`with_passed_scopes`), unless `runs_passed_scopes` excludes the call, as [Closures passed to
  calls](#closures-passed-to-calls) describes.
* `Ok`, `Some`, `Err`, value methods and calls of anything other than a path have no callee.

A call of the scanned fn itself forwards nothing. A call whose last segment is the fn's name is
recursive when the path is unqualified and the fn isn't associated. Inside an impl or trait, an
unqualified `parse(x)` can't call the method `parse`, so it forwards the free fn. A call whose
qualifier is a name of `Self`, or a method call `self.name(..)`, which calls through `Self`, has one
of three outcomes, which `BodyScanner::self_call_recursion` decides as a `Recursion`:

* `Certain`: the call is recursive and records nothing. This is the outcome outside a trait impl,
  for a trait impl without a self type (`FnItem::trait_impl_self_type`), and for a qualifier that is
  the trait's name, such as `Submitter::submit(self)` or `<Self as Submitter>::submit(self)`.
* `No`: in a trait impl, the qualifier is `Self` or the self type, and
  `FileIndex::has_inherent_fn` finds the type's inherent fn of that name. Rust looks up inherent fns
  before trait methods, so the call forwards that fn like any other call, spelled as written.
* `Possible`: the same, but the file has no such inherent fn. Another file may declare it, so the
  call records its callee as a nested callee only. A bullet for it is kept, and a missing bullet
  isn't reported. A `self.name(..)` call's nested callee is `Self::name`, since an unqualified one
  would keep the bullet of any fn whose last segment is `name`.

The `Recursion` is part of the `Callee`, so `callee_of`'s adaptor peeling and in-place transparency
keep it: a possibly recursive call under `.inspect_err(..)`, in a call or closure binding, or as the
value of an in-place closure records its nested callee too. Cases 5 and 6 of [Values that leave the
fn](#values-that-leave-the-fn) build their `Either` and `EitherUnknown` obligations from the
callee's spellings without checking the recursion. The mapped errors leave the fn either way, so a
bullet for them is right even for recursion, and in the possible case the callee, spelled
`Self::name`, documents the call when it forwards the inherent fn.

#### Closures passed to calls

`with_passed_scopes` completes a call's `Callee` from its arguments. A closure or an async block,
also behind references, and an async block behind the future wrappers that [Future
wrappers](#future-wrappers) lists (`passed_scope_position`, `passed_async_block`), and a `let`
closure binding passed by name (`named_closure_binding`), are `passed_scopes`, by position and
whether they are passed by name (`PassedScope`), when `runs_passed_scopes` lets the call run them.
It doesn't for the methods whose closures get an item, a value or an error, which have rules of
their own (`ITEM_METHODS`, the value methods, the error adaptors, `SINK_METHODS` and
`CLOSURE_ADAPTOR_METHODS`), for `OWN_RULE_FNS` (`timeout`, `timeout_at`, `block_on`) and `SINK_FNS`,
for a `SPAWN_FNS` call with one argument, which [Spawned tasks](#spawned-tasks) traces, and for
`RUN_ELSEWHERE_FNS` (`spawn_scoped`, `spawn_local`, `spawn_on`).

A fn path or a callable parameter passed by name is neither a passed scope nor a spelling of the
call: only the callee forwards the call's errors, so `get_or_try_init(Self::init)` forwards
`get_or_try_init` alone. The adaptors, sinks and spawn fns that have rules of their own still
forward a fn named to them (`classify_chained_fn`, `classify_callable_value`, `task_source`).
`visit_expr_call` and `visit_expr_method_call` record a callable parameter that a call of
`SPAWN_FNS` or `RUN_ELSEWHERE_FNS` takes by name, also behind `&` and future wrappers, such as the
`body` of `tracker.spawn(body)`, among `nested_callees` (`record_spawned_params`), since the task
may run it beyond the fn.

Every obligation with a callee is recorded through `record_call`: `record_forward`,
`record_context_forward`, `record_either_unknown`, the `Either` of `record_mapped_forward`, the
wrapping `Err(E::V(e))` of `record_err_call` and `wrap_binding`, and the mapper branch of
`record_err_helper_call`. After recording the call, `record_call` unwraps each passed scope with
`unwrap_scope`, with the adaptor that maps the call's error as the obligation tells: none, a
conversion, the `Either`'s errors, an unknown mapper or a context. So a call is unwrapped wherever
its error leaves the fn: at a `?`, a tail or a `return`, through a call binding, a `match` or
`if let` arm that passes the error on, or a helper. A call whose result the fn handles never reaches
these, so its scopes stay nested, as the walk's own visit leaves them. A recursive or possibly
recursive call records no obligation and unwraps nothing.

`unwrap_scope` visits the scope as `classify_in_place_closure` and `classify_in_place_async` do: the
body at the current depth, with the closure's parameters hiding the outer bindings of their names,
and the value and `return` values classified at the call's site (`in_place_return_site`). A closure
whose body is an async block is visited through the block. A closure that returns an `Option`, or
that declares a return type that isn't a `Result` (`closure_declares_no_result`, as [Closure
values](#closure-values) describes), isn't unwrapped. The scope's own calls don't take the
`binding_mapping` of the call it is passed to.
Three things differ:

* The closure's value may be a plain value, such as the `1` of `retry(|| 1)`, which the call turns
  into its `Ok` value, so `unwrapped_value_site` holds the call's site, and `record_opaque` records
  no site there that isn't error-shaped. A closure with no exit thus adds nothing, which is the
  first condition of the heuristic, and only exits reach `record_call`, which is the second. A task
  that a spawn runs sets no `unwrapped_value_site`, since its value is the `Result` that the outer
  `?` of `handle.await??` unwraps.
* A `let` closure passed by name (`PassedScope::is_named`) is unwrapped with `exit_anchor` set to
  the position of the call's obligation, unless an enclosing one is set already, and `record`
  records every obligation of the closure there: at the call's `?`, or at the callee's name for a
  tail or `return` value. So the statement-level `allow` on the call that the heuristic's
  assumption asks for covers them, as it covers a closure written in the call. Opaque sites keep
  their own positions, since each is confirmed on its own statement.
* `exit_adaptor` holds the adaptor, composed with the one of an enclosing unwrapped scope
  (`BoundAdaptor::compose`): an outer adaptor that builds errors, is unknown or adds a context
  replaces the inner one, and an outer conversion keeps an inner adaptor that maps the error itself.
  `record` maps each obligation recorded at depth 0 by it (`map_exit`): a conversion converts an
  unchanged `Forward` or `Direct`, unless the error is of the target type already; built errors make
  a callee an `Either` and a `Direct` error `Mapping::Into`; an unknown mapper makes a callee an
  `EitherUnknown` and a `Direct` error `Converted { target: None }`; and a context makes a callee a
  `Context` forward and a `Direct` error what `context_mapping` gives. A `HelperError` stays as it
  is.

#### Closure values

`syntax::types::declared_type` classifies a type as written into a `DeclaredReturn`: `Result` for a
path whose last segment ends with `Result` (`is_result_path`); `Unknown` for an `Option`, also
behind references, and for a type that mentions anywhere an `impl Trait`, a `_`, a type macro, a
`Result` path, a qualified self type or a path whose first segment the caller's `is_opaque_name`
holds for (`OpaqueTypeFinder`); and `NotResult` for anything else. `declared_return` reads a
`ReturnType`, whose `Default` is `()` and so `NotResult`. Nothing is resolved: an alias is opaque,
not followed.

The callee of a call carries `Callee::declared_return`, which only `path_callee` and the `self.`
branch of `callee_in` resolve; every other `Callee`, such as a macro's or a callable parameter's
value, is `Unknown`. `path_callee` gives `NotResult` to a call of a variant or a tuple struct,
`variant_spellings`, the upper camel case branch of the constructor spelling that
`constructor_spellings` uses for [Error expressions](#error-expressions), when the call's form is
`CallForm::Path` and its value isn't a future that the fn runs. `T::ctor` constructor fns aren't
read this way. Any other path's return comes from `path_return`, which reads the path as written,
so `T::new` of a generic `T` stays `Unknown`:

* A callable parameter that no local binding shadows combines the outputs of its callable bounds
  (`callable_param_return`), which `items::callable_outputs` collects into
  `FnItem::callable_param_outputs` from the forms that `is_callable_type` accepts: a fn pointer and
  a `Fn*` bound give `CallableOutput::Call`, an `AsyncFn*` bound `AsyncCall`, and a `Future` or
  `IntoFuture` bound `Unknown`.
* Any other one-segment path combines the free fns of the file in scope (`free_fns`), which a local
  binding hides.
* `Q::name`, where `Q` isn't a generic parameter (`SymbolScope::is_generic_param`), and
  `self.name(..)` (`self_method_return`) combine the inherent fns named `name` of the file's impls
  of `Q`, or of the scanned fn's own type when `Q` is a self name, and only those with a `self`
  receiver for a method call (`inherent_fn_return`). Trait and trait impl fns are never candidates,
  since an inherent fn of another file may be the one called.

`combine_declared_returns` gives what all candidates agree on, and `Unknown` for none or a mix.
`FileIndex::declared_return` classifies one `HelperFn` with the type parameters of the fn and of its
owner (`HelperFn::owner_generics`), the file's `type` aliases and `use .. as ..` renames
(`is_alias_name`), and `Self` in a trait or in an impl of a type whose name ends with `Result`, as
opaque names. For a call whose value is a future that the fn runs (`is_future`), the declared type
is the future, not its output, so a fn that isn't `async` is `Unknown` unless it returns
`impl Future<Output = ..>`, whose output is classified, and a `Fn*` parameter is `Unknown` while an
`AsyncFn*` one is read by its output.

`record_forward` uses `declared_return` only at a plain value site (`is_plain_value_site`): the
value site of a closure or an async block being unwrapped (`unwrapped_value_site`), or a tail site
inside a nested scope, and only for an unmapped forward. A `NotResult` callee there records nothing:
no obligation, no nested callee and no unwrapping of its own passed scopes. The fn's own tail and
`?` sites, whose values are `Result`s, ignore it, so a mis-resolution can't drop an obligation of
the fn itself, and so do mapped and context forwards, since an adaptor on a non-`Result` doesn't
compile.

A closure that declares a return type that `declared_return` classifies as `NotResult`, with the
fn's generic parameters, the file's aliases and an opaque `Self` (`is_opaque_type_name`), has no
exits (`closure_declares_no_result`). `unwrap_scope` and `called_let_closure` skip it, so it is
visited only as a nested scope, where `NestedScope::declares_no_result` makes `visit_expr_closure`
skip its value and `visit_expr_return` skip the `return` values of the innermost closure or async
block, unless an in-place closure inside owns them. A `let` binding of such a closure
(`record_closure_binding`) gives its tail callees `NotResult`, so a call of it inside another
closure is no exit either. Error factories, mappers and adaptor closures read the closure's value
as before.

`unwrap_scope` sets `unwrapped_closure_can_annotate` for a closure passed to a call that declares no
return type, whose body isn't an async block, and that shows no `Result` of its own
(`closure_has_result_evidence`): no `?` outside nested scopes, and no value or `return` value with
an `Ok(..)` or `Err(..)` branch or a branch under `.map_err(..)`, `.context(..)`,
`.with_context(..)`, `.and_then(..)`, `.or_else(..)`, `.ok_or(..)` or `.ok_or_else(..)`
(`is_result_value`). It is saved and restored with `unwrapped_value_site`. `record_forward` passes
`Obligation::is_unresolved_closure_value` to `record_call` and `record` for an unmapped forward of
an `Unknown` callee at the value site of such a closure; every other obligation has it unset. The
flag survives `map_exit`, so the outer call's adaptor still shapes the suggested bullet. At the end
of `scan`, an obligation loses the flag when an unflagged obligation has an equal kind, so a callee
that is also an ordinary exit keeps the ordinary message whatever the order. `missing_call_finding`
words a flagged obligation as "can't tell whether `g` can fail", with the suggested bullet and the
annotation, at the same position; a bullet paired with the obligation settles it as it settles any
call.

#### Spawned tasks

`spawn_task_arg` accepts a call or method call of `SPAWN_FNS` (`spawn`, `spawn_blocking`, by last
segment or method name) with exactly one argument, the task. `task_source` names what the task runs,
after peeling the future wrappers (`peel_future_wrappers`, see [Future wrappers](#future-wrappers)):
a closure or an async block in `scope_index`, also as a `let` closure binding, is a
`TaskSource::Scope`; a call, a call binding, a callable parameter or a path that `callable_path`
names is a `TaskSource::Call` with its `CallBinding`; anything else, such as a field, a parameter
that isn't callable, or a closure or an async block outside `scope_index`, such as one inside a
`pin!(..)`, is `TaskSource::Unknown`. A scope outside the index would otherwise be dropped by
`unwrap_scope`, and the task's errors with it.

`traced_join` reads the join failure of an expression `X.await` (`JoinFailure::TaskJoin`, head
`tokio::task::JoinError`) or `X.join()` (`JoinFailure::ThreadPanic`, head `std::thread::Result`), or
of a timeout's result that runs `X` under `?`, `.expect(..)` or `.unwrap()` (`TaskJoin`), as the
second `?` of `timeout(d, X).await???` has it, where `X`, also as the value of a closure that runs
in place, is a traced spawn call or a variable whose `SpawnedTask` is traced, also behind `&` or
`&mut` (`(&mut handle).await`). `timed_out_future` finds the timeout's future: it peels parentheses,
`.await`, future wrappers and the adaptors that keep the `Ok` value (`.map_err(..)`, `.inspect(..)`,
`.inspect_err(..)`, a one-argument context), steps into the last argument of `block_on(..)` or the
only one of `recv.block_on(..)`, and takes the second argument of `timeout` or `timeout_at`. It
peels no `.map(..)`, `?`, `.expect(..)` or `.unwrap()`, so each `?` level is counted once.
`classify_inner_try` tries it before its looser `chain_root` lookup, which peels every method, so
`block_on(timeout(d, f))??` is traced, and nothing that passed before changes. An awaited `X` is
taken after peeling future wrappers (`peel_future_wrappers`), and so is the awaited spawn of
`is_awaited_spawn`, so `Box::pin(tokio::spawn(run())).await??` is traced. `classify_fallible` checks
it first, after peeling every error adaptor but the `.await` (`peel_join_adaptors`):
`record_join_failure` records a `Direct` error of the head, at the `?` or at the start of the
expression, mapped by the outermost adaptor (`bound_adaptor`): unchanged, `Converted` for a
conversion, `Mapping::Into` for built errors, `Converted { target: None }` for an unknown mapper,
and `context_mapping` for a context. No `From` conversion of the file respells the head. Then
`joined_task` reads the task's result, a traced join under `?`, `.expect(..)` or `.unwrap()` after
peeling adaptors, as the outer `?` of `handle.await.map_err(Error::Join)??` or a tail
`handle.join().expect(..)` has it, or a name in `scope_result_bindings` (see [Bindings](#bindings)),
and `classify_task` classifies it by its source, mapped by the outermost adaptor of the result: a
scope is unwrapped, a call is the bound forward of its `CallBinding`, and an unknown source is an
opaque site described as "the error that the task itself returns". The spawn call itself never
reaches `callee_of` in these paths, so the spawn fn is never a callee.

#### Future wrappers

A future wrapper turns a future into another one with the same output, so the scan takes it as the
future it wraps. One recognizer, `future_wrapper_operand`, peels one layer after parentheses, from
three tables of `known_apis.rs`:

* a call of a `FUTURE_WRAPPER_FNS` path (`Box::pin`, `Box::new`), matched by its last two segments,
  with exactly one argument;
* a call of a `FUTURE_WRAPPER_METHODS` method (`.instrument(..)`, `.in_current_span()`,
  `.with_subscriber(..)`, `.with_current_subscriber()`, `.boxed()`, `.boxed_local()`) with at most
  one argument;
* a `FUTURE_WRAPPER_MACROS` macro (`pin!`, by its path's last segment, so `std::pin::pin!` and
  `core::pin::pin!` too) whose tokens parse into exactly one expression (`macros::parse_body`).

The operand is a `Cow<syn::Expr>`: `Borrowed` from the body for a call or a method call, and `Owned`
for a macro, whose operand is parsed from its tokens with the original spans. `peel_future_wrappers`
peels every layer, in any order, and stays borrowed until it meets a macro. `wrapped_future` gives
the peeled future when the expression is a wrapper and the future isn't a `Borrowed` closure or
async block. Those are scopes of the body, which a call that they are passed to or a task that runs
them unwraps through `scope_index` instead, so `retry(Box::new(|| ..))`,
`retry(Box::pin(async { .. }))` and a closure value that returns `Box::pin(async { .. })` keep their
own rules. An `Owned` async block isn't in `scope_index`, which `ScopeIndexer` builds outside macro
bodies, so `passed_async_block` gives none for it, and `task_source` maps a scope position that the
index doesn't hold to `TaskSource::Unknown`, rather than leave it to `unwrap_scope`, which would
drop it. A future that runs in place, awaited, joined by `try_join!`, run by `block_on(..)` or timed
out by `timeout(..)` (`awaited_async_block`, `run_async_block`), runs an `Owned` async block in
place all the same, since `classify_in_place_async` visits the block itself.

A type may have a method that shares a `FUTURE_WRAPPER_METHODS` name
(`is_future_wrapper_method_call`), so a wrapper method is a wrapper only around a future that the fn
runs. `wrapped_future` takes an `is_future` flag, and the scan sets it where it knows the value is
such a future: under a `.await` (`peel_awaited_error_adaptors` reports one peeled under error
adaptors), inside another wrapper, and in the future positions, which are the futures of `try_join!`
(`classify_future`), `timeout(..)` and `block_on(..)` (`callee_in(x, true)`), what a spawned task
runs (`task_source` binds a call with `call_binding_in(x, true)`), the closure values that produce
the futures of a sink (case 11 of [Values that leave the fn](#values-that-leave-the-fn)), and the
value of a closure whose call is such a future, as in `c().await` after `let c = || x.boxed();`
(`classify_in_place_closure` for a closure that runs in place, and `future_tail_callee` beside a
closure binding's `tail_callee` for one that doesn't). The `let` binding of an in-place closure
call, as in `let f = c(); f.await?`, runs the closure's value as a future when `BindingExitFinder`
finds the binding awaited on its way out (`BindingExit::is_awaited`). `classify_scrutinee`
classifies an awaited binding as a future for the `match` and `if let` forwarding
(`match_forwarding`, `forward_binding`), and `scrutinee_binding` resolves the binding with
`is_awaited_scrutinee` for a `let`-`else`, a kept-binding match and `.or_else(..)`, so
`match s.await { Err(e) => Err(e), .. }` and `let Err(e) = s.await else { .. }` forward the wrapped
call. Elsewhere, as at a `?` or a tail that nothing awaits, `self.builder().boxed()?` forwards
`boxed`. A `let` binding can't tell yet how its name is used, so it keeps both bindings
(`CallBinding::unawaited`, see [Bindings](#bindings)), also for a call of a closure whose value may
be a wrapper method. A call on `self`, such as `self.instrument(job)`, is never a wrapper
(`is_future_wrapper_method_call` rules out the receiver `self`): a method called on `self` is taken
as the fn's own method. The fn wrappers and the macro wrapper are wrappers everywhere: their value
can only be awaited, so no other use of them compiles.

The same peeling is used wherever the scan meets a future:

* `classify_fallible` classifies the wrapped future in place of the wrapper (case 3 of [Values that
  leave the fn](#values-that-leave-the-fn)), and runs an awaited wrapped async block, or one run by
  `block_on(..)`, borrowed or owned, in place (`awaited_async_block`, `blocked_on_async_block`,
  case 1).
* `callee_in`, `bound_call` and `bound_adaptor` see through wrappers, so every caller does: `let`
  bindings, adaptors, `match` and `if let` scrutinees ([Bindings](#bindings)), the futures of
  `try_join!`, `timeout(..)` and `block_on(..)`, the `and_then` and context callees and a closure's
  `tail_callee` and `future_tail_callee`.
* `passed_async_block` peels them around an async block passed to a call ([Closures passed to
  calls](#closures-passed-to-calls)), run by `block_on(..)` or `timeout(..)` (`run_async_block`),
  or joined by `try_join!`, `passed_scope_position` and `named_closure_binding` around a closure
  passed to a call, and `bind_local` around a closure bound with `let`, through
  `peel_borrowed_future_wrappers`, which stops at a macro, whose closure isn't in `scope_index`,
  and `task_source` around what a spawned task runs ([Spawned tasks](#spawned-tasks)). So a boxed
  closure, as in `retry(Box::new(|| ..))`, `spawn_blocking(Box::new(|| ..))` or
  `let c = Box::new(|| ..); c()?`, is unwrapped as the closure is: `Box<F>` calls `F`.
* `traced_join` and `is_awaited_spawn` peel them around an awaited task handle, and `bind_local`
  around a spawn call that it binds, so a wrapped handle is traced as the handle it wraps.
* `chain_root` peels them around a `timeout(..)` at the root of an inner `?`'s chain, so
  `Box::pin(timeout(d, load())).await??` forwards `load` at the inner `?`.
* `is_async_closure` and `closure_result` peel them around a closure's async block, so
  `|| Box::pin(async { .. })` is an async closure, which doesn't run in place, and its value is the
  block's tail, as for `|| async { .. }`.
* `callee_of` gives no callee for a wrapper around an async block of the body, as for the block
  itself, so an adaptor on an awaited wrapped block, as in
  `Box::pin(async { .. }).await.map_err(Error::Wrap)?`, is classified as on the block.
* `rewrapped_binding` keeps the binding of a name that a `let` wraps under the same name, as in
  `let fut = std::pin::pin!(fut);`.
* `origin` peels them around a site's value, a wrapper method only under a `.await`, so a message
  names what the wrapper wraps, as in
  "`Box::pin(..).await.context(..)?` forwards an error whose source can't be traced" for a wrapped
  async block, as for the block without the wrapper.

#### Conversions

`?` converts an error into the fn's own error type with `From`, and so do `.into()` and `X::from` in
an `Err(..)` argument. When the error's type has a conversion into the own error type in the file
(`FileIndex::convert`), the error is respelled with the conversion's variants first and the old
spellings after them. In a `Result<_, DecodeError>` fn with `impl From<ProtocolError> for
DecodeError { fn from(e: ProtocolError) -> Self { Self::Invalid(e) } }`:

* `Err(ProtocolError::MalformedFrame(..).into())` is `Direct(DecodeError::Invalid)`, also spelled
  `ProtocolError::MalformedFrame`.
* `usize::try_from(n).map_err(|_| ProtocolError::MalformedFrame(..))?` maps `try_from`'s error into
  `DecodeError::Invalid`.

The conversion applies at a `?` site to `Direct`, `Either` and closure errors, and to an `Err(..)`
whose argument is converted. Errors whose type has no such conversion in the file keep their
spellings. An `Either`'s errors keep the mapper's spelling first (`convert_mapped`), since its `as`
clause names the explicit mapping. In an `anyhow` fn no conversion of the file applies:
`convert_error` skips the lookup, because `FileIndex::convert` matches only the target's last
segment, which a file's `Error` enum would match.

A conversion is explicit when the code spells it (`.into()`, `Into::into`, `From::from`, `X::from`,
`Box::new`), and implicit at a `?`. `BodyScanner::explicit_conversion` gives the target of an
explicit one, and `passed_binding_mapping` the mapping of the argument of an `Err(..)` that passes
an `Err(e)` binding on. `forward_binding` sets `binding_mapping` while it classifies the scrutinee,
and `record_forward` applies it to the calls it records, after its recursion handling, so a possibly
recursive `self.submit().map_err(Into::into)?` stays a nested callee.

#### Query builders

A method on a `sqlx` query builder is qualified by the builder's type, so that the forward names the
exact function. `BUILDER_FNS` maps the builder fns, called as `sqlx::<fn>` or unqualified, to their
types: `query` and `query_with` build a `Query`, `query_as` and `query_as_with` a `QueryAs`, and
`query_scalar` and `query_scalar_with` a `QueryScalar`. The type passes through
`BUILDER_KEEPING_METHODS` (`bind`, `persistent`) and through `let` and assignment bindings. So
`sqlx::query_scalar(SQL).bind(id).fetch_one(&pool).await?` forwards `QueryScalar::fetch_one`.

#### Match-forwarding

The y-scope code often forwards a callee's error through a binding:

```rust
match self.start_job(spider_job_id).await {
    Ok(_) | Err(ClientError::InvalidJobState(_)) => {}
    Err(error) => return Err(error.into()),
}
```

The rule applies to `match scrutinee { .. }` and to `if let Err(e) = scrutinee`, including an `if
let` in a `&&` let-chain. It classifies the scrutinee as a tail value when all of these hold:

* The scrutinee is a call, or a variable with a call binding, after peeling references, and for the
  variable `.clone()` too (`forwarding_scrutinee`), such as `match &load()`, or `match &r` after
  `let r = load();`.
* An arm's pattern, or the let pattern, is `Err(ident)`, also under a match guard.
* That arm's body, or the `if` block, passes the binding on unchanged, up to a conversion or an
  anyhow context: `Err(ident)`, `Err(ident.into())`, `Err(X::from(ident))`, `Err(ident.clone())`,
  `Err(ident.context(..))`, `Err(ident).with_context(..)`, `bail!(ident)`, `Err(anyhow!(ident))`,
  or `return Err(..)` of any of these. `Err(ident @ subpattern)` binds `ident` too, and forwards a
  subset of the callee's errors.
* `callee_of` names the scrutinee's callee.

A binding passed on this way records no `Direct(anyhow::Error)` for its `bail!` or `anyhow!`, and no
opaque site for its `Err(..)`. When the scrutinee's callee can't be named, as in
`match (self.f)() { .. }`, nothing is forwarded, and the `Err(..)` is an opaque site. Two related
shapes are handled too:

* An arm that wraps the binding in a variant, `Err(Error::Cache(error))` or `return Err(Error::Db {
  source: error })`, maps the callee's error into `Either { callee, errors }`, and the `Err(..)`
  records nothing itself.
* A catch-all arm that applies `?` to its binding, `result => result?`, forwards the scrutinee when
  `callee_of` names its callee, also after an arm that takes every error. Its `?` is then a
  forwarded site, which `visit_expr_try` doesn't classify, so the forward through the arm's call
  binding (see [Bindings](#bindings)) isn't recorded again, and which records no opaque site. Any
  other use of a whole-value arm binding, such as `result => result.map_err(f)?` or
  `result @ Err(_) => result?`, forwards through that call binding at its own site.
* `callee_of` gives `Err(ident)` of an enclosing `Err(ident)` pattern the scrutinee's callee, so
  `Err(e).map_err(f)` in such an arm is classified as `.map_err(f)` on the call is: a `Forward`, an
  `Either` or an `EitherUnknown`. A `.context(..)` on an `Err(..)` that match-forwarding passed on
  records nothing more.

#### Opaque sites

An opaque site is a place where an error leaves its scope but the scan can't attribute it. The scan
records it, at every depth, as an `OpaqueSite` in `opaque_sites`, which
[`errors-doc-opaque`](#errors-doc-opaque) reports and counts for the presence of
`Forwarded from values`. `errors-doc` reports nothing for these sites and keeps no bullet for them.
It reads them in two places only: a site at depth 0 makes the body fallible (`is_infallible`), and
adds the `Forwarded from values` alternative to the messages of stale bullets
(`has_own_depth_opaque_site`).

`record_opaque(position, site, is_error_shaped, description)` records a site in `opaque_sites`.
Examples are `?` on a variable or field, a tail variable without a call binding, an untraced awaited
handle, the outer `?` of `x??` and a returned `x?` (except `timeout` and a traced task), a sink
without a callable, a receiver-value method, an unnameable callee, an unparsable `select!` or
`try_join!` at a `?` site, an `Err(..)` of a value or of a converted value, an unresolved mapper or
`.context(..)` on a value, and each postfix `?` of an unparsable macro. Nothing is recorded in these
cases:

* The position is a forwarded site, one that match-forwarding attributed.
* The innermost nested scope returns an `Option`.
* The site is a tail site in a nested scope, and it isn't error-shaped (`is_error_shaped`). A
  closure's value may be anything, such as the name of a `.map(|s| s.name)`, so only `Err(..)`,
  `.ok_or(..)`, `.ok_or_else(..)`, `.map_err(..)`, `.context(..)` and an awaited task are
  error-shaped.
* The site is the `unwrapped_value_site` of a closure passed to a call being unwrapped, and it isn't
  error-shaped, for the same reason.

The sites that the scan attributes record none: a call under an unresolved mapper is an
`EitherUnknown`, an `Err(..)` of a helper whose errors are all unknown is a `HelperError`, an
`Err(..)`, `.ok_or(..)` or `.ok_or_else(..)` of a builder whose body the scan can't read, also one
named in `.ok_or_else(f)`, is a `ReturnedFrom`, a traced task's join error is a `Direct` error, also
under a timeout, and its result, also bound with `let` or by the `Ok(r)` of a timeout, is what the
task runs, a literal or a message built in place (`Err(())`, `Err(format!(..))`,
`Err("..".to_owned())`) has no error to name, an operator expression returned in `Err(..)` is a
`Direct` error of the fn's own type, a binding of a value that is always `Ok(..)` or of a plain
block is in `in_place_bindings`, and a `.clone()` of an error built in place is the error.

The sites are kept in a `BTreeMap` by position. A position visited again keeps the record of the
shallower depth, so the site of an in-place closure or an awaited async block is at the fn's depth,
with the description of that visit, whose bindings hide the closure's parameters.

The description names the site and the origin of its value, from `site_origin`: the origin that a
binding records in `value_origins` ("`` `cursor`, bound from `store.open()` ``", "an item of `rx`",
"a value bound by a pattern of `x`"), a parameter, a field, or the rendering of the expression with
`syntax::expr_text::render`. A name without a recorded origin is `UNTRACED_ORIGIN` ("an error whose
source can't be traced"), rather than the name again. Inside another origin, such as "an item of
`rx`", `origin_of` gives such a name as itself. A pattern on a name gives that name's origin ("a
value bound by a pattern of the parameter `x`"), and is untraced if the name has none and the
pattern binds it again (`if let Some(e) = e`). A `let` whose initializer doesn't render is named by
its kind (`bound_from`: "`` `r`, bound from an `if` ``"). At the `?` where the value of an in-place
scope's `let` binding leaves (`in_place_try_exit_origins`, filled by `visit_stmts`), the scope's
value is described through the binding:
"`` `r?` forwards `r`, bound from an awaited async block, whose value is the parameter `x` ``".
`visit_expr_method_call` records the origin of the parameters of the closures passed to each method
call in `closure_contexts`, by the closure's position (`closure_param_origin`): "the error of" the
receiver for the error parameter of `.or_else(..)` and `.map_or_else(..)`, and "an item of" the
receiver for `ITEM_METHODS`. An assignment to a local binding, such as `event = parse();` after
`let mut event = None;`, replaces its origin with `UNTRACED_ORIGIN`, and `bind_block_lets` records
the assignments of a block's other statements again, in order, after the `let`s before them, so a
block's value classified after its visit sees the assignment too:
`let mut r = first(); if c { r = second(); } r` is an opaque site. Origins are for messages, with
one other use: a name in `value_origins` is a local binding, so it shadows a callable parameter of
that name (`callable_param_callee`) and a parameter's error-building method
(`is_error_building_method_call`). Like the other binding maps, the origins of the names that a
block's own `let` statements bind end with the block, so a later message, or a callable parameter
after the block, sees the outer binding. A block whose value is classified after its visit binds its
`let`s again with `bind_block_lets`. A site at a `?` is shown as the `?`'s operand as written, which
`visit_expr_try` renders into `try_operand_texts` by the `?`'s position, so `r.map(..)?` isn't shown
as the `r?` it is classified as. An operand that is a block, an `if`, a `match` or an async block is
shown with its contents elided, such as `{ .. }?`.

A postfix `?` in macro tokens is a `?` after an identifier or a parenthesized or bracketed group, so
tracing's `?id` sigil in `tracing::info!(id = ?id)` doesn't count. Neither does a `?` after `impl`
or `dyn` (`impl ?Sized`), or after a `#name` interpolation. `macros::try_operator_positions` gives
the position of each. The tokens of a quasi-quoting macro (`quote!`, `quote_spanned!`,
`parse_quote!`, `parse_quote_spanned!`) are code it builds, so their `?` are no sites.

A message renders a long method chain that `render` rejects as its root, an elision and as many of
its last links as fit, such as `sqlx::query_scalar(..)...await.context(..)?.with_context(..)`
(`expr_text::render_or_last_method`). If the root doesn't render or doesn't fit beside the last
link, the message names the site as "a `?`" or "a returned value" instead, followed by its origin.

#### Macros

`macros::kind` dispatches on the macro path's last segment:

* anyhow: `bail!`, `ensure!`, `anyhow!` and `format_err!`, with or without the `anyhow::` prefix.
  `bail!` and `ensure!` record `Direct(anyhow::Error)` at depth 0, unless match-forwarding applies.
  `anyhow!` and `format_err!` only build a value, so they record nothing outside an `Err(..)` in a
  return position. All of them mention `anyhow::Error`.
* `select!` (`tokio::select!`, `futures::select!`, bare `select!`): parsed with a custom `syn`
  parser for `[biased;] (pat = expr [, if cond] => body [,])* [else => body [,]]`. A body that
  starts with `{` is parsed as a block that ends at its closing brace, so the next arm's `()`
  pattern isn't parsed as a call of it. The futures, guards and arm bodies are visited at the
  current depth, so a `?` in an arm is an obligation of the fn. The patterns are ignored. In a
  return position, the arm bodies are the macro's value.
* `try_join!`: parsed as an expression list. In a return position, each future is classified as a
  call whose error leaves the fn.
* Generators: the bodies of `stream!` and `try_stream!` are visited as a nested scope, like an async
  block, with the same lookahead for in-place `let` bindings as a block (`visit_stmts`). A body
  that doesn't parse, such as one with `for await`, keeps its postfix `?` sites in that nested
  scope too.
* Pattern-taking macros: `matches!`, `assert_matches!` and `debug_assert_matches!` are parsed as an
  expression, a comma, and a `syn::Pat` with an optional `if` guard. Only the expression and the
  guard are visited, so `matches!(r, Err(X::Y(_)))` mentions nothing.
* Diverging macros: `panic!`, `unreachable!`, `todo!` and `unimplemented!`, parsed like everything
  else. They never produce a value, so they are no callees, and `is_diverging` counts them.
* Everything else (`Other`), including the assert family: the tokens are parsed as a
  comma-separated expression list, and then as a block's statements. If one parse succeeds, the
  result is visited at the current depth. If both fail (`tracing::info!(id = ?id, "..")`), the
  scanner records only mentions, one per identifier in the tokens, and an opaque site at each
  postfix `?`. A `Result` that the macro evaluates to forwards the macro, as a call's forwards its
  callee: in a return position, at a `?`, or anywhere else `callee_of` is asked for a callee,
  including the value of an unwrapped closure passed to a call, such as the `json!(..)` of
  `retry(|| json!(x))`, and of a traced task. The macro's path, with `!` after its last segment,
  is its spelling and a mention. `SymbolPath::parse` keeps a trailing `!` too, so a bullet for
  `write!` matches the macro and not a fn `write`, and the other way round.

#### Library API tables

`known_apis.rs` holds every table of library APIs that the scan recognizes by name:
`PASS_THROUGH_METHODS`, `SINK_METHODS`, `SINK_FNS`, `ITEM_PRODUCING_METHODS`,
`ITEM_KEEPING_METHODS`, `ITEM_METHODS`, `OPTION_CLOSURE_METHODS`, `RECEIVER_VALUE_METHODS`,
`ARGUMENT_VALUE_METHODS`, `BUILDER_FNS`, `BUILDER_KEEPING_METHODS`, `SPAWN_FNS`,
`RUN_ELSEWHERE_FNS`, `OWN_RULE_FNS`, `CLOSURE_ADAPTOR_METHODS`, `FUTURE_WRAPPER_METHODS`,
`FUTURE_WRAPPER_FNS`, `FUTURE_WRAPPER_MACROS`, `IN_PLACE_FNS`, and the `CALLABLE_TRAITS` of the item
walk, with the fixed heads of a traced task's join failure, `JOIN_ERROR_HEAD` and
`THREAD_PANIC_HEAD`. Every table is matched by the last segment of a fn path or a macro path, or by
a method name only, so a same-named fn of any type is treated the same way. `FUTURE_WRAPPER_FNS` is
the exception: it is matched by the last two segments, since `pin` and `new` alone name too many
fns. A new library shape is supported by extending a table, and by a test in `body.rs` that shows
the shape it covers.

### Comparison

`FnCheck::findings` compares the `ErrorsSection` with the `BodyFacts`, using the fn's scope, the
`FileIndex` and the `QualifierLinks`. Obligations are first deduplicated by `ObligationKey`, which
leaves out an `EitherUnknown`'s mapper description and keeps the mapping, so each key is reported
once, at its first site, and a callee forwarded with two mappings is two obligations. All matching
uses the two-pass `SymbolScope::pair`, whose `Pairing` also keeps the pairs of keys: errors of
`Direct` obligations against direct bullet heads, errors of `Either` obligations against the same
heads (for misplacement), callees against call bullets, and callees against the direct heads whose
last segment isn't UpperCamelCase (`callee_heads`, for misplacement). An `as` target `Self` matches
a name of `Self`, so ``as [`Self`]`` and ``as [`Error`]`` are the same in `impl Error`.

A callee takes one bullet. Right after the pairing, `duplicate_call_bullets` finds each placed call
bullet whose resolved path names the same callee as an earlier placed one's, both links or both code
spans, whatever their `as` clauses. `names_same_callee` in `resolve.rs` decides it: two `Own`
targets with equal last segments, or two full or unresolved paths equal by `full_paths_equal`, with
an unresolved path as written and `PathAnchor::Unanchored`. So ``[`store::load`]`` repeats
``[`load`]`` under `use store::load;`. Each duplicate's pairs are removed from `calls`, so it pairs
with nothing and the obligations see only the first bullet, and it goes into `reported_calls`. Its
finding names the first bullet and, if that bullet pairs with an obligation, the bullet that the
callee's group requires.

Then `call_groups` groups the call obligations by callee (`CallGroups`), closed transitively: two
are in one group when they pair with a common call bullet, when their primaries have the same
`CalleePath::suggested`, or when one primary is a `Path` call and `documents_callee` holds for a
bullet with its path and the other. A group's requirement is its members' common `call_requirement`.
Outside an `anyhow` fn, members that differ, or a member whose mapping has more than one target
(`ObligationKind::has_several_targets`: a `Forward` mapped `Several` ways, or an `Either` or `Into`
with more than one target), make the group mixed, which requires `Absent` and records each member's
ways for messages (`ObligationKind::ways`, `Mapping::ways`): unmapped, mapped into each target,
mapped another way for a `Several` mapping's unnamed targets, converted into, wrapped in an
`anyhow::Error`, mapped with an unresolved mapper. In an `anyhow` fn, every group is
`Uniform(Absent)`.

Each obligation is documented by a paired bullet whose `as` clause fits its `AsRequirement`, or by
any paired bullet that is misplaced or malformed. A call obligation is documented by a paired bullet
that fits its group's requirement, or, if the bullet is shared (`is_shared_call_bullet`: an
obligation paired with it pairs with another placed call bullet, as two differently qualified
bullets for same-named methods do), by one that fits the obligation's own requirement. When a
group's paired bullets exist but none documents a member, one mismatch is recorded per group
(`mismatched_groups`), and a group is reported missing once (`missing_groups`), at the first member
that reaches it. The mismatch and missing findings of a mixed group list its ways and suggest the
bullet without `as`. Mapped and callee placements, and `mapped_call_of`, suggest the group's
bullet too.

In an `anyhow` fn, `mapping_requirement` and `call_requirement` are `Absent` for every obligation,
and `fits`, which the direct and call checks use in place of `satisfies`, is true for any `as`
clause, so a bullet with one still documents what it names. After the stale findings,
`anyhow_as_findings` reports each placed bullet with an `as` clause that no other finding reported,
with the bullet without the clause. `extra_bullet_findings` and `stale_findings` record what they
report in `reported_directs` and `reported_calls`, so each bullet gets one finding. A trait method
declaration of an `anyhow` fn gets the same finding for each placed `Returned directly` bullet with
an `as` clause (`contract_findings`), with the message that `anyhow_as_message` builds for both.
Outside an `anyhow` fn, a declaration's placed `Returned directly` bullet whose `as` clause has more
than one link gets a finding that suggests the bullet without the clause.

An `as` clause names one target, so every requirement but `Absent` is satisfied only by an `as`
clause with exactly one link (`satisfies`). A clause with more is reported with `, which names more
than one target` (`describe_mismatched_as_clause`).

* `Direct { error, mapping }`: `Absent` for `Unchanged` and `Several`; `TypeOrVariants { target }`
  for `Converted { target: Some(..) }`, which accepts the type or one of its variants, since a
  `From` impl in another file may build either; `Unchecked` for an unknown target; and `Target`
  with the one target of `Into { errors }` (`target_requirement`), or `Absent` for more than one.
* `Forward { mapping }`: as for `Direct`, and `Context` needs ``[`anyhow::Error`]``. In an `anyhow`
  fn, a `Context` needs the call's bullet like any other forward: no head documents it.
* `Either { errors }`: `Target`, matched by any spelling of its one error.

The target of `Into { errors }` and `Either { errors }` is its error's `Spellings::paths`
(`mapped_targets`), once each. So `.map_err(|_| Outer::V(Inner::X))` and
`.map_err(|e| Outer::V(T::new(e)))` are targeted only by `Outer::V`, a `From` respelling still
counts, and two branches that build `Outer::V(Inner::A)` and `Outer::V(Inner::B)` name one target.
The messages and suggestions name each target's first path. A head naming `Inner::X` pairs with
nothing there, and is reported as data of `Outer::V` (`head_mention`).
* `EitherUnknown`: `Unchecked`, any `as` clause with one link.
* `HelperError { error_type }`: a head that names `error_type` or one of its variants, or any head
  when `error_type` is unknown. A call bullet never documents it.

Every paired bullet that fits documents the obligation. When paired bullets exist but none fits, the
first one that documents no other obligation and has no finding gets an `as` finding; if there is
none, the obligation is missing. When no call bullet exists for an `Either` or a `Forward` mapped
`Several` ways, a well-formed head in either subsection that names one of its mapped errors
(`ObligationKind::mapped_errors`) and no `Direct` error is a mapped placement: one finding per
head, naming each call whose errors it stands for, with the bullet that replaces it. The `mapped`
pairing pairs these errors with the heads. When no direct bullet pairs with a `Direct` error mapped
`Into` errors or `Several` ways, a well-formed head that
names one of the errors and pairs with no error is a mapped-target placement
(`mapped_target_finding`), reported with the bullet that replaces it, in place of the missing
finding. When no call bullet exists for a `Forward`, an `Either` or an `EitherUnknown`, a
well-formed head in either subsection that pairs with its callee in `callee_heads` and with no error
is a callee placement (`record_callee_placement`), with the call bullet that replaces it.

Before the obligations are checked, `report_inner_first_bullets` finds the inner-first bullets: a
placed direct bullet with an `as` clause whose head pairs with nothing in `directs`, `mapped` or
`callee_heads`, and which documents no `HelperError` (`bullets_of_error_type`), gets one finding
for each `Direct` error that an `as` target names by `paths_match`, such as
``[`Inner::X`], as [`Outer::V`]`` for `Err(Outer::V(Inner::X))`. The finding is at the bullet and
suggests the error's primary spelling with the `as` clause of its mapping. The bullet goes into
`reported_directs`, so no stale, mapped-target or misplaced finding repeats it, and the error's
obligation goes into `respelled_directs`, so a `Direct` without a paired bullet isn't also reported
missing. A paired bullet keeps its `as` mismatch instead, and a misplaced or malformed one is
skipped.

After the mismatches, `extra_bullet_findings` reports each placed bullet that is paired, a direct
bullet with a `Direct` error or a call bullet with a callee, but documents no obligation and has no
finding: its `as` clause fits none of the ways the body maps what it names, which the message lists.
For call bullets this happens only beside another bullet of a shared callee, since a duplicate
pairs with nothing.

Reverse checks find stale documentation, for placed bullets only:

* A direct bullet that pairs with no `Direct` or `HelperError` error, but pairs with a callee in
  `callee_heads`, names a function: it is reported for removal beside the call's bullet.
* Any other direct bullet is stale when its head pairs with no `Direct` or `HelperError` error and
  doesn't name the fn's own error type (`names_own_error_type`), unless `head_mention` finds that
  the body writes what it names where it may be an error. `head_mention` matches the head against
  the mentions and the data mentions with `matches_mention`, and has three outcomes:
  * `MayBeError`: a mention matches, or a data mention none of whose constructors is in the
    `Spellings::paths` of an error the fn builds (`ObligationKind::built_errors`: a `Direct` error,
    its `Mapping::Into` targets, an `Either`'s errors, and the `built` errors of a `Several`
    mapping). The head is kept, since the path may be
    an `Err` assigned and returned later, a `break` value, an error handed to a call, a carrier or
    an unparsed macro, or an error built in a closure that a chain returns.
  * `ErrorData(head)`: only data mentions of built errors match. The bullet is reported as naming
    data of `head`, the primary spelling of the first built error in obligation order whose paths
    hold the outermost built constructor of the first matching data mention, or `Type` for a
    `ReturnedFrom` of a constructor fn `Type::ctor` of another file whose call holds it.
  * `Unmentioned`: nothing matches, and the bullet gets the stale finding.

  No opaque site or unresolved mapper keeps a head: what an unresolved mapper builds is documented
  by the `as` clause of its call's bullet, which the `EitherUnknown` requires, and an error that
  leaves through an opaque site goes under `Forwarded from values`. A head for a variant that a
  call's error is mapped into, such as `X::V` for `.map_err(X::from)`, isn't kept: the call's bullet
  documents it with `as`. A head that pairs with an `Either`'s error, such as `Error::Sql` for
  `.map_err(Error::Sql)`, is reported before `head_mention`, since the mapper mentions it, with the
  call bullet that documents it (`mapped_call_of`).
* A call bullet is stale when no callee pairs with it and `is_stale_forward` holds. A callee is
  kept in these cases:
  * A nested callee matches it, exactly or loosely, such as a `?` inside the async block the body
    hands to `Self::spawn_body`, or the callee of a possibly recursive call of a trait impl method.
  * It names a callable parameter of the fn that the body hands to a spawn fn by name, such as
    `body` in `tracker.spawn(body)`, which `record_spawned_params` adds to the nested callees.

  A callee that the body only mentions is stale, even beside an opaque site, such as a fn path or a
  callable parameter passed by name to a call, or a callable parameter that the body stores. So is
  the callee of a task that the fn spawns from a call's future without awaiting it, such as `upload`
  in an un-awaited `tokio::spawn(upload(job))`, since its error leaves neither the fn nor a nested
  scope, the spawn fn of a traced task, and the callees of `select!` arms and of `tokio::join!(..)`,
  whose bindings are opaque.
* `names_own_error_type` matches with `matches_exactly`, so a qualified head whose last segment is
  the own type's name, such as `sqlx::Error` in a `Result<T, Error>` fn, is taken as the own type
  and never stale.
* Beside an opaque site at depth 0, both stale messages add that the bullet may move under
  `Forwarded from values`.
* A call bullet that names a closure the body binds with `let` (`BodyFacts::closure_names`) is told
  that a closure is never a callee, whether it is linked or, without a parameter of the name, a
  code span.

Messages quote a call bullet's reference as written, a link or a code span
(`CallBullet::reference`).

`check_builders` checks the `ReturnedFrom` obligations against `ErrorsSection::builder_bullets`,
after the obligation loop, whose `ReturnedFrom` arm does nothing, and before the stale passes, so
that the direct bullets it reports are in `reported_directs` when they run. Its own state is a
`BuilderCheck`: the builder bullets that name a builder of the body (`named`), that document one
(`used`) and that have a finding (`reported`), and the direct bullets taken in the old form
(`adopted_directs`).

* `names_builder` matches a bullet with an obligation's builder: a code span of the same name for a
  callable parameter, and for a fn path, `documents_callee` with the bullet's resolved path, a link
  or a code span, as for a call bullet.
* `documents_builder`: a bullet that names the builder documents it when it is misplaced or
  malformed, or when its head fits (`fits_builder_head`: the type or one of its variants by
  `names_type_or_variant`, or any head for an unknown type) and its `as` clause fits
  `mapping_requirement(mapping)`, which also makes `anyhow` fns take none.
* `check_undocumented_builder` handles an obligation that no bullet documents. With bullets that
  name its builder, the first one that documents nothing and has no finding gets a head or an `as`
  finding (`builder_mismatch_finding`), and else the obligation is missing. Without them, it takes
  the first placed builder bullet that names no builder of the body or a nested one and whose head
  fits, reported for its clause; else the first direct bullet in the old form (`old_builder_bullet`:
  not adopted, paired, reported, nor in `mapped` or `callee_heads`, with a head that fits the
  error's type, the fn's own error type or a variant of either, or anything for an unknown type),
  reported with the clause to add if it is placed and silently taken otherwise; else it is missing.
* `builder_bullet_findings` then reports the builder bullets without a finding: a misplaced one, a
  placed one that names no builder of the body nor a nested builder (`BodyFacts::nested_builders`)
  as stale, one that names a fn in a code span, told to link it, and one with an `as` clause in an
  `anyhow` fn, with `anyhow_as_message`.

The suggestion (`builder_suggestion`) is ``* [`<head>`] returned from <callable><as> if ...``, with
the `error_type`, else the parent of a `Type::ctor` builder, else `<type>` and a hint; a code span
for a callable parameter and a link with `CalleePath::suggested` otherwise; and the `as` clause of
`mapping_requirement`. `describe_built` shares `describe_mapping` with `describe_direct`, so a
conversion reads ", converted into [`E`]" in both.

Misplaced bullets are reported at the bullet with the subsection they belong to, unless a placement
reported them. A misplaced head under `Forwarded from calls` that pairs with no error but names a
callee in `callee_heads`, or an error a call's error is mapped into (`mapped_call_of`), beside the
call's bullet, is reported for removal instead (`misplaced_direct_finding`). A `NoSubsections` or
`Empty` section in a fn whose body isn't infallible gets a no-subsection finding, and the comparison
still runs, so each missing finding names its bullet. The finding names `Forwarded from values` when
the body has no obligation and no literal error, so its only error sources are opaque sites at depth
0, the same sites that make `errors-doc-opaque` require the subsection once they are confirmed.

Positions: missing findings are at the obligation's position. Stale, misplacement, `as` and format
findings are at the bullet's first doc line and column. Section findings are at the header or the
section's first line. The messages are built in `check.rs` (`missing_direct_finding`,
`missing_call_finding`, `mismatch_finding`, `describe_mixed`, `duplicate_call_findings`,
`mapped_placement_finding`, `extra_bullet_findings`, `record_callee_placement`,
`misplaced_direct_finding`, `stale_findings`, `anyhow_as_findings`, `anyhow_as_message`,
`contract_findings` and `format_message`), and name callees as the body writes them (`Self::load`,
`Type::func` or a bare method name).

## errors-doc-opaque

The user-facing behavior is in [`docs/rules/errors-doc-opaque.md`](rules/errors-doc-opaque.md). The
rule reuses the model of `errors-doc` and adds no analysis of its own:

1. `errors_doc_opaque::Checker::check` gets the syntax tree and skips test modules, as `errors-doc`
   does, and builds the `FileIndex`.
2. `items::collect` walks the file. A fn without a block, or without a `# Errors` section, is
   skipped.
3. `body::scan` gives the fn's `opaque_sites`. Each one is a diagnostic at its position, with the
   description and, for a nested site, the scope's kind in its message.
4. `presence_diagnostic` checks the `Forwarded from values` subsection, phase B of
   [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23). The sites without
   a `nested_scope` are at the fn's own depth, and `FileContext::is_confirmed` tells which of them a
   statement-level `allow` of the rule confirms, by line. The subsection is the first header of
   `ErrorsSection::subsections` of kind `ForwardedFromValues`, which also holds titles that only
   resemble it, at any level. Without that header and with a confirmed site, the finding is at the
   `# Errors` header; with the header and no confirmed site, it is at the header, and names the
   confirmed nested sites, if any.

The rule reads the section's subsection headers, but neither its bullets nor anything that
`errors-doc` keeps or reports. It checks a section of any shape: a section without subsections can
only miss the subsection.

The diagnostics have the whole fn as their anchor span and no fn header, so only a suppression whose
lines hold the site's line confirms a site. The presence findings are on the docstring, in the fn's
header, where an `allow` of the rule is rejected, so they can't be suppressed. The suppression rules
that make a confirmation one statement long are in [Suppression internals](#suppression-internals).

When both rules run, the item walk, the file index and the body scan run twice per fn. They cost
little next to parsing, which the `FileContext` does once.

## Parameter sections

`type-params-doc` and `trait-params-doc` check sections of the same shape: one top-level bullet per
parameter, ``* `name` - description``. `doc/param_section.rs` holds everything they share, so the
two rules differ only in which items they check and which names those items have.

`ParamSectionKind` names a kind of section by its title and the noun its messages use:
`TYPE_PARAMETERS` (`Type Parameters`, "generic parameter") and `PARAMETERS` (`Parameters`,
"parameter"). The title must match exactly, so `# Type parameters` and `# Arguments` are not
sections of either kind.

`ParamSectionKind::parse(doc_lines)` selects the section with
[`section::find`](#parsing-the--errors-section) and groups it with `DocSection::content`, so
selection, fences, link definitions and continuation lines behave exactly as for `# Errors`. Each
top-level bullet becomes a `ParamBullet`, whose `BulletForm` is one of:

* `Nameless`: the bullet starts with prose.
* `NonCanonical { name }`: the bullet starts with a reference whose code is `name`, either a code
  span (`` `T` ``) or a code link (``[`T`]``), but isn't canonical.
* `Canonical { name }`: the bullet starts with a bare code span, then ` - `, then a non-blank
  description. The description may continue on the next lines.

Sub-bullets belong to their bullet and are never parameters. Prose in the section is ignored, and so
are the lists it introduces. `DocSection::content` marks a top-level bullet with `follows_prose`
when a prose paragraph comes right before it, and `parse` splits the bullets into lists at those
bullets. A list that follows prose and has only `Nameless` bullets is dropped, so a prose list such
as "Short names are used to: * Reduce verbosity." isn't reported bullet by bullet. A `Nameless`
bullet in any other list is still a parameter bullet that lacks its name.

`ParamSection::compare(required, accepted)` compares the bullets with the item's parameters.
`required` are the names that must be documented, `accepted` are further names a bullet may document
without being required. It reports, in this order:

1. `DuplicateHeader` for each later header with the same title at the same level.
2. Per bullet, in source order: `NamelessBullet` without a name; `UnknownName` for a name in neither
   list; `DuplicateBullet` for a name an earlier bullet has; else `NonCanonicalBullet` if the bullet
   isn't canonical. A non-canonical bullet still documents its name.
3. `Missing` at the header for each required name that no bullet has.

`compare` is only meaningful for an item that has parameters. The rules handle the other two cases
themselves, with the shared messages:

* An item with parameters but no section: `missing_section_message`, at the docstring's first line.
* A section on an item without parameters: `no_parameters_message`, at the header, instead of an
  `UnknownName` per bullet.

Messages, with `T` the title, `N` the noun and `I` the item as `DocItem::description` gives it (for
example ``fn `load` ``):

* `` I has Ns but no `# T` section; add one with a bullet for each of `'a`, `Item` ``
* `` I has no Ns; remove the `# T` section ``
* `` the docstring has a second `# T` section at the same level; merge them ``
* `` this `# T` bullet doesn't start with the N it documents; write "* `name` - description" ``
* `` write this `# T` bullet as "* `name` - description" ``
* `` `# T` documents `x`, which isn't a N of I; remove the bullet ``
* `` `x` is already documented on line 12; remove this bullet ``
* `` `# T` doesn't document `x`; add "* `x` - ..." ``

The order of the bullets isn't checked against the order of the parameters.

`syntax/doc_items.rs` walks the items that both rules, and [tuple-returns-doc](#tuple-returns-doc),
look at. `doc_items::collect(syntax_tree, skip_tests)` returns a `DocItem` (kind, name, attributes
and `ItemLines`) for every fn, struct, enum, union, trait and type alias, including the ones nested
in modules and fn bodies. Its `DocItemKind` tells free fns, inherent methods, trait impl methods and
trait method declarations apart, and each kind carries the item's signature if it is a fn, or its
generics otherwise. `DocItem::generics` gives the item's own generics either way, and
`DocItemKind::signature` the signature of a fn. With `skip_tests`, it skips `#[cfg(test)]` items
with everything in them and fns with a `test` attribute, as the `errors-doc` item walk does. All
three rules check only documented items: `doc_lines::collect_documented` gives an item's doc lines
only when at least one of them is non-blank.

## symbol-order

The rule checks the "Symbol ordering" convention of the y-scope Rust `coding-style.md`: items are
grouped by visibility, ordered by kind within a group, and each type is directly followed by its
impl blocks.

### Checked scopes

The rule checks two kinds of scopes, each on its own:

* Modules: the file root and the body of every inline `mod name { .. }`, nested ones included.
  Items in fn bodies and other blocks are not in a module scope and aren't checked.
* Inherent impl blocks (`impl Type { .. }` without a trait) in a checked module, whatever module
  their type is defined in.

Trait impl blocks and trait declarations aren't checked inside. Their item order follows the trait
or rustfmt's `reorder_impl_items`.

If the rule skips test code, an out-of-line test module file is skipped, as
`FileContext::is_test_module` decides, and so is every item with `#[cfg(test)]` (or a `cfg(all(..))`
that requires `test`), including whole `mod tests` blocks and inherent impl blocks, and every fn
with a `#[test]`-like attribute, as `doc_items` skips them. Otherwise, those items are counted like
any other, and the body of a `#[cfg(test)] mod tests` is checked as a module.

In a module, these items are exempt: they are neither checked nor counted, so they may sit anywhere,
and the items around them are compared as if they weren't there.

* `use` and `extern crate` items.
* Modules, both `mod x;` declarations and inline modules. An inline module's body is still checked
  as its own scope.
* `macro_rules!` definitions and item-position macro invocations.
* `extern` blocks and items `syn` keeps as verbatim tokens.
* Impl blocks whose self type isn't a struct, enum or union defined in the same module (see below).

In an inherent impl, associated types, macro invocations and verbatim items are exempt.

### Sort keys

Each counted item gets a sort key. The scope is in order when the keys don't decrease.

In a module, the key is `(group, category)`, and the type category carries `(anchor, impl rank)`
(`Category::Type` in `keys.rs`), compared after the category itself:

* `group`: the item's `VisibilityGroup` (`syntax/visibility.rs`): `pub`, `pub(crate)`,
  `pub(super)`, `pub(in path)`, private. `pub(in crate)` counts as `pub(crate)`, `pub(in super)` as
  `pub(super)`, and `pub(self)` as private. An impl block has no visibility of its own and takes
  its type's group.
* `category`: const 0, static 1, type 2, fn 3. Structs, enums, unions, traits, trait aliases and
  type aliases are all types, in any order among themselves, and an impl block has its type's
  category.
* `anchor`: for a type, its index in the module's items; for an impl block, its type's index. Types
  never conflict on it, since their indices increase in source order, and it puts each impl block
  right after its own type.
* `impl rank`: 0 for the type itself, 1 for an inherent impl, 2 for an impl of a crate-local trait,
  3 for an impl of any other trait.

An impl block belongs to a type when its self type, without parentheses, is a path of exactly one
segment (generic arguments allowed) that names a struct, enum or union defined in the same module.
`impl crate::a::Foo`, `impl<T> Trait for T`, `impl Trait for &Foo`, `impl dyn Trait` and impls on
type aliases are exempt. When the module defines the name more than once, as `#[cfg]` variants do,
the impl block belongs to the nearest definition before it, or else to the first one.

A trait is crate-local when `CrateNames::is_crate_path` (`syntax/crate_names.rs`) holds for its
path: the path starts with `crate`, `self` or `super`, or its first segment is a trait or module the
file defines, or a name the file imports with a `use` rooted at `crate`, `self`, `super` or one of
its own modules. A path with a leading `::`, a std or prelude trait (`Display`, `From`, `Clone`),
and a trait of another crate of the same workspace (`spider_core::Task`) are external. A negative
impl (`impl !Send for Foo`) is ranked by its trait like any other.

In an inherent impl, the key is `(category, group)`: an associated const is `(0, pub)` whatever its
visibility, and a fn is `(1, group)`. So consts come before fns, and fns are ordered `pub` first,
private last. Consts aren't ordered among themselves.

### Minimal moves

Reporting every item whose key is smaller than the key of some earlier item would cascade: one
private fn at the top of a module would flag every `pub` item after it. Instead, the rule keeps a
longest non-decreasing subsequence of the keys in place, and flags only the items outside it. Moving
exactly the flagged items, each to the place its diagnostic names, sorts the scope, and no smaller
set of moves does.

Among the longest subsequences, the rule keeps the one whose indices are lexicographically smallest,
so for equally long choices the earlier items stay and the later ones move. With `pub a`, `fn b`,
`pub c`, the kept items are `pub a` and `fn b`, and `pub c` is flagged. With `fn a`, `pub b`, either
item could move, and `pub b` is flagged.

The sequence is found by the quadratic dynamic program: the length `L[i]` of the longest
non-decreasing subsequence that starts at each index, then a greedy walk that starts at the smallest
`i` with the maximum `L[i]` and steps to the smallest later `j` with `key[j] >= key[i]` and `L[j] =
L[i] - 1`. Scopes hold at most a few hundred items, so the quadratic cost is negligible.

A flagged item always conflicts with some kept item: with no larger kept item before it and no
smaller kept item after it, it would extend the kept subsequence. `moves::place` panics in that
impossible case, since it means `moves::kept` is wrong.

### symbol-order diagnostics

One diagnostic per flagged item, at the item's first token after its outer attributes (its
visibility, or its keyword):

```text
<item> should come <after|before> <reference>: <reason>
```

* `<item>` and `<reference>` describe an item by its group, its kind and its name, such as
  ``pub(crate) fn `load` `` or ``private struct `State` ``, and the same way inside an inherent
  impl, such as ``pub const `LIMIT` ``. An impl block is described without a group, as
  ``impl `State` `` or ``impl `Display for State` ``, and a negative impl as
  ``impl `!Send for State` ``. A trait's path segments are joined by `::`, and its generic
  arguments are dropped, as are the self type's.
* `<reference>` is the last kept item whose key is at most the flagged item's key, with `after`. If
  there is none, it is the first kept item, with `before`. So a misplaced impl block is told to come
  after its type or its type's last kept impl.
* `<reason>` compares the flagged item with the kept item it conflicts with: the first kept item
  before it with a larger key, or else the last kept item after it with a smaller key. The first key
  component that differs gives the reason:
  * group: `pub items come before private items`, with the two groups' names.
  * category: `consts come before fns`, with the plurals `consts`, `statics`, `types and their
    impls` and `fns`.
  * anchor, or impl rank against rank 0: `a type's impl blocks directly follow it`.
  * impl rank: `inherent impls come before impls of crate traits`, `impls of crate traits come
    before impls of external traits`, or `inherent impls come before impls of external traits`.
  * In an inherent impl: `associated consts come before fns`, or `pub fns come before private fns`.

Examples:

```text
src/a.rs:12:1: ORG001 symbol-order: pub fn `run` should come after pub struct `Runner`: pub items come before private items
src/a.rs:30:1: ORG001 symbol-order: impl `Display for Runner` should come after impl `Runner`: a type's impl blocks directly follow it
src/a.rs:41:5: ORG001 symbol-order: pub fn `new` should come before private fn `helper`: pub fns come before private fns
```

The anchor span runs from the first line of the earlier of the flagged and the reference item to the
last line of the later one, so a change anywhere between them, such as an inserted item that makes
an old one misplaced, reports it. The fn header is the flagged item's `ItemLines::header`, so an
`allow(symbol-order)` right above the item, or between its doc and its signature, covers it.

## type-params-doc

The rule checks the `# Type Parameters` section that the y-scope Rust `coding-style.md` requires
whenever an item has generic parameters, as the review guide's "`# Type Parameters` is required
when type parameters exist" repeats.

Checked items, from `doc_items::collect`: documented free fns (nested ones too), inherent methods,
trait method declarations (with or without a default body), structs, enums, unions, traits and type
aliases. Not checked:

* Trait impl methods: their docstring is optional, and the trait declaration documents the
  parameters.
* An item without a docstring. Like `errors-doc`, which skips a fn without an `# Errors` section,
  the rule only checks docstrings that exist.
* Test code, if the rule skips it, as `doc_items::collect` and `FileContext::is_test_module` decide.

An item's generic parameters are its own `Generics::params`, in declaration order:

* A lifetime parameter is named with its tick, `'a`, as Spider writes it in
  `components/spider-tdl/src/ffi.rs`.
* A type parameter and a const generic are named by their identifier.

Not parameters of the item: an impl block's own generics (a method documents only its own), a
trait's generics on its methods, elided and anonymous lifetimes (`&self`, `'_`), `impl Trait`
argument types, and `for<'a>` bound lifetimes.

Checks, with the [shared messages](#parameter-sections) of `TYPE_PARAMETERS`:

* A documented item with at least one generic parameter and no `# Type Parameters` section: the
  missing-section message at the docstring's first line, listing every parameter.
* A section on an item without generic parameters: the no-parameters message at the header.
* Otherwise, `compare(params, [])`: missing, unknown, duplicate, nameless and non-canonical bullets,
  and duplicate headers. A bullet must spell a lifetime with its tick, so `` `a` `` for `'a` is an
  unknown name plus a missing parameter.

Every diagnostic has the item's span as its anchor and the item's header as its fn header.

## trait-params-doc

The rule checks the two `# Parameters` conventions of the y-scope Rust `coding-style.md` and review
guide ("`# Parameters` only in trait declarations"): a trait declaration documents its methods'
parameters, and nothing else has a `# Parameters` section. The heading is `# Parameters`, as the
guides and the existing uses in CLP and Spider write it; `# Arguments` isn't recognized.

Checked items, from `doc_items::collect`, documented, and not test code if the rule skips it:

* Trait method declarations, with or without a default body.
* For the reverse check, every other item `doc_items::collect` returns: free fns, inherent methods,
  trait impl methods, structs, enums, unions, traits and type aliases.

A trait method's parameters are its typed inputs, without the receiver (`self`, `&self`, `&mut
self`, `self: Box<Self>`):

* An identifier pattern (`job_id: JobId`, `mut buffer: Vec<u8>`) is a required name. A name with a
  leading underscore, such as `_context`, is required too.
* `_` is skipped.
* A destructuring pattern (`(a, b): (u8, u8)`, `Point { x, y }: Point`) is skipped. The identifiers
  it binds are accepted names: a bullet may document them, but none is required. A binding with a
  subpattern (`point @ Point { .. }`) counts as a destructuring pattern, so `point` is accepted.

Checks, with the [shared messages](#parameter-sections) of `PARAMETERS`:

* A documented trait method with at least one required name and no `# Parameters` section: the
  missing-section message at the docstring's first line, listing the required names.
* A section on a trait method with neither required nor accepted names: the no-parameters message
  at the header.
* Otherwise, `compare(required, accepted)`.
* A `# Parameters` section on any other documented item: at the header, `` `# Parameters` belongs
  only in trait method declarations; remove it from <item> ``. Its bullets aren't checked.

Every diagnostic has the item's span as its anchor and the item's header as its fn header.

## tuple-returns-doc

The rule checks the tuple convention of the y-scope Rust `coding-style.md`: a tuple return value is
documented as a bulleted list of its elements, in order, after the intro `A tuple containing:`. For
a `Result` of a tuple, the intro is `A tuple on success, containing:`, after the "on success"
convention of `# Returns`. The rule was requested in
[y-scope/yscope-linter#17](https://github.com/y-scope/yscope-linter/issues/17), after variants such
as `On success, a tuple containing:` drifted across CLP.

Checked items, from `doc_items::collect`: documented fns of every kind, with
`DocItemKind::signature` giving their signature (free fns, nested ones too, inherent methods, trait
impl methods and trait method declarations), whose docstring has a section that
`section::find(doc_lines, "Returns")` selects. Test code is skipped if the rule skips it, as for the
other docstring rules.

`TupleReturn::of(&sig.output)` classifies the return type as written:

* An `impl Trait` type with a `Future<Output = R>` bound is peeled to `R`, once, with
  `types::impl_future_output`. An `async fn`'s `sig.output` is already its declared type.
* A `Type::Tuple` of at least two elements, after `peel_type_parens`, is a plain tuple return.
* A `Type::Path` for which `types::is_result_path` holds (its last segment ends with `Result`, as
  for `errors-doc`), and whose first generic type argument is such a tuple, is a `Result` of a
  tuple.
* Anything else is not checked: `()`, `(A,)`, `Result<(), E>`, wrapper types such as `Option<(A,
  B)>`, type aliases, argument-less `*Result` aliases and `dyn Future` returns.

The section is grouped with `DocSection::content`. Then:

* The intro is right when the first content line starts a prose paragraph and that paragraph, with
  its lines joined, is exactly the intro. Otherwise the intro message is reported at the first
  content line, or at the header if the section is empty.
* The element list is the top-level bullets whose `num_prose_before` is 1 if the section starts with
  prose, and 0 if it starts with a bullet: the list right after the first paragraph, or the list the
  section starts with. A list after a later paragraph, such as one under a `## Errors` subsection,
  is never counted, and sub-bullets never are. `num_prose_before` counts prose paragraphs only, so
  a non-prose block between the intro and the list, such as a fenced code block, is ignored.
* The count is checked when the intro is right or the element list isn't empty. So a wrong prose
  intro with no list gets only the intro message, and a section that starts with a wrong number of
  bullets gets both messages at its first bullet.
* A non-empty list with the wrong count gets the count message at its first bullet: "add a bullet
  for each element" for too few, and "keep one bullet per element" for too many.
* An empty list after a right intro gets the count message for 0 elements at the intro, unless the
  section has bullets after a later paragraph. Then the message says that no list follows the intro,
  and asks to move the bullets up.

Messages, with `f` the fn's bare name, as in `errors-doc`, `M` the number of bullets in the
element list, and `S` the subject `` `f` returns a tuple of N elements `` or `` `f` returns a
`Result` of a tuple of N elements ``. The subject names the count after the noun, so its article
doesn't depend on the number:

* `` `f` returns a tuple; start `# Returns` with "A tuple containing:" ``
* `` `f` returns a `Result` of a tuple; start `# Returns` with "A tuple on success, containing:" ``
* `` S, but `# Returns` lists M elements; add a bullet for each element, in order ``
* `` S, but `# Returns` lists M elements; keep one bullet per element, in order ``
* `` S, but no list follows the `# Returns` intro; move the element bullets right after it ``

Every diagnostic has the item's span as its anchor and the item's header as its fn header.

## Suppression internals

The suppression forms and their user-facing semantics are in
[`docs/suppression.md`](suppression.md). This section describes `src/suppression.rs`.

`suppression::parse(comment_lines, header_end, width)` runs inside `FileContext::new`, before any
rule, with the run's `comment-greedy-wrap` width:

* A comment line is a candidate when it is a plain `//` comment and its trimmed text starts with
  `yscope-linter:`. Doc comments are never candidates, so a suppression can't leak into rustdoc.
* `split_candidates` parses each candidate once with `Directive::parse` into a `Candidate`. The
  reason of an own-line candidate whose directive parses with a reason (`Directive.has_reason`)
  continues on the following lines for which `is_reason_continuation` holds: the line continues the
  block (`CommentLine::continues_block`), isn't empty or a candidate, and the line above it, the
  candidate or the last continuation line, is full before it. `greedy_wrap::is_full` decides that
  with the rule's own fit test (`UnderfilledLine::find` on the two lines as one paragraph), so the
  width, the column counting and the code spans and links that move whole are those of
  `comment-greedy-wrap`, and a reason that rustfmt's `wrap_comments` wraps stays one reason. These
  lines are taken from the stream, and `Candidate.last_line` is the last of them. A misplaced
  candidate continues too, since its reason is still a reason. An invalid or reasonless one, or a
  trailing one, continues on no line. Indentation plays no part.
* Candidates and their continuation lines are removed from the comment stream that
  `comment_lines()` returns. The removed lines break the run of consecutive lines, so a candidate of
  any form, valid or not, ends a `comment-greedy-wrap` block.
* `Directive::parse` reads the keyword of a `SuppressionKind`, the list of `RuleSelector`s and the
  reason. It expands the selectors to rules, without duplicates, and splits off the deprecated ones.
  An unknown keyword, an unknown or meta selector, or a missing reason (for every form but
  `allow-end`) is an `InvalidSuppression`.
* A misplaced directive, a trailing `allow-item` or an `allow-file` after the header, is invalid
  before its rules are looked at, so it gets no other diagnostic.
* A placed directive that names a deprecated rule gets one `unused-suppression` per deprecated rule,
  at its comment. If it names only deprecated rules, it becomes no suppression at all, so it opens
  and closes no region.
* A rule that `RuleId::is_confirmed_per_statement` marks, `errors-doc-opaque`, is taken out of a
  directive that names it only by a set (`Directive.set_only_statement_rules`), and out of any form
  but `allow` (`Parser::reject_statement_rules`). Each is a `StatementRuleRejection`: the rule, the
  comment's position and the `InvalidSuppression`, which becomes an `invalid-suppression` there. A
  directive left without rules becomes no suppression, so an `allow-start` or `allow-end` of only
  that rule opens or closes no region. The message of a set rejection depends on the form: a
  body-level `allow` is told to name the rule by its name or code, and any other form, or an `allow`
  that `reject_header_statement_rules` later finds in a fn's header (`is_in_header`), is told to
  name the set's other rules, since naming the rule there would be rejected too.
* A `Parser` processes the candidates in source order, and keeps the open regions.

The result is `ParsedComments`: the `Suppressions`, the remaining comment lines, the
`invalid-suppression` diagnostics, the `unused-suppression` diagnostics of deprecated rules, and the
statement rule rejections.

Each valid suppression has a `Scope`:

* `Unit { lines, is_statement_unit }`, for `allow`. A trailing `allow` covers its own line. An
  own-line `allow` covers the next unit, which starts at the first following line that isn't an
  own-line candidate or one of their continuation lines: the whole comment block starting there
  (`block_last_line`), or else that single line, with `is_statement_unit` set.
* `Item { lines }`, for `allow-item`, once located.
* `Region { start_line, end_line }`, for a matched `allow-start` and `allow-end`. `open_regions`
  opens one region per rule, and `close_regions` closes the open region of each rule it names.
  Regions that opened at the same `allow-start` and close at the same `allow-end` become one
  suppression. An unclosed start, an end without an open region, and a second start of an open rule
  are invalid.
* `File`, for `allow-file` at or before `header_end`. A later one is invalid.

`Suppression::covers` decides whether a suppression covers a diagnostic. Only rule codes that the
suppression names are covered, never meta codes. A `Unit` also covers a diagnostic whose fn header
intersects its lines, so one `allow` above a fn, or between its doc and its signature, covers every
`errors-doc` finding of the fn. A `Region` covers the lines strictly between its ends.

`allow-item` needs the syntax tree, so it is resolved in `FileContext::finish`:

* Parsing records an `UnlocatedItem` with its target line: the first following line that isn't an
  own-line candidate. A trailing `allow-item` is invalid.
* When some item is unlocated, `finish` parses the file and calls `syntax/item_lines.rs`, which
  collects every item with its span and its header, from its first attribute or doc line through the
  line where the item itself starts. Items include nested ones, and the fns, consts and types of
  impls and traits.
* `locate_items` picks the outermost item whose header holds the target line, and the suppression
  covers that item's span. Without one, the suppression is invalid.
* When the file failed to lex or parse, `reject_items` makes each `allow-item` invalid, with a
  message that says why its item can't be located.

An `allow` in a fn's header can't confirm a rule confirmed per statement. `FileContext::finish`
handles it after the `allow-item`s, before the statement units are extended:

* When some `Unit` names such a rule, or some `allow` names one only by a set
  (`ParsedComments::needs_fn_headers`), `finish` gets the tree with `optional_syntax_tree` and
  collects the fn headers with `item_lines::fn_headers`: those of free fns, impl and trait fns, and
  nested fns, from the first attribute or doc line through the line where the fn itself starts.
* `reject_header_statement_rules` takes such rules out of each `Unit` whose lines intersect a fn
  header, with a `StatementRuleRejection` for each, and drops a suppression left without rules. It
  marks the set rejections of such a `Unit` as in a header, which changes their advice. The lines
  are those before `extend_statements`, so an own-line `allow` above a statement whose block holds a
  nested fn isn't in a header, while a trailing `allow` on a one-line fn is.
* The statement rule rejections, from parsing and from the headers, become `invalid-suppression`
  diagnostics only for the rules in the run's `RuleSet`, so a run without `errors-doc-opaque`
  reports none. A rejection in test code that its rule skips is dropped too, since the rule reports
  nothing there (`FileContext::skipped_test_lines`): the whole file if it is an out-of-line test
  module, and otherwise the lines of each test item from `test_code::test_item_lines`. For an
  `allow` or an `allow-item` (`StatementRuleRejection::is_item_scoped`), the own-line `//` comments
  directly above the item count too (`SkippedTestItem::covers`), so that an `allow` in a `#[test]`
  fn's header or an `allow-item` above a `#[cfg(test)]` module counts as in it. An `allow-file`,
  `allow-start` or `allow-end` above a test item covers more than the item, so it is still reported.
  The syntax tree is parsed for this only when a rule confirmed per statement skips test code and
  the file may have a rejection.

`Suppression::covers` needs no change for these rules: their diagnostics have no fn header, so only
a `Unit` whose lines hold the site's line covers one, and rule ids keep the confirmations of
`errors-doc` and `errors-doc-opaque` apart.

`FileContext::confine_units` runs the header rejection and then the statement extension below, both
for `finish` and for `FileContext::is_confirmed`, with fn headers and statement lines that the
context computes once (`fn_headers`, `statement_lines`). `Suppressions::confirms(rule_id, line)`
then tells whether a `Unit` that names the rule holds the line, the test that `covers` applies to a
diagnostic without a fn header. `finish` locates the `allow-item`s first, which only adds `Item`
scopes, so the two agree on every `Unit`.

A statement unit is extended in `FileContext::finish` too, after the `allow-item`s:

* When some unit has `is_statement_unit` (`has_statement_units`), `finish` gets the tree with
  `optional_syntax_tree`, so a parse failure records no skipped rule and adds no `parse-error`.
* `syntax/statement_lines.rs` collects every `syn::Stmt` but `Stmt::Item`, nested ones included,
  with `item_lines::of`, so each has a span and a header from its first attribute through the line
  where the statement itself starts.
* `statement_lines::collect` also records each statement's start, the position of its first token.
* `extend_statements` takes the statements whose header holds the unit's line and that start at or
  before the line's first token in the source text, and the unit then runs through the latest of
  their last lines. An item in a body, a line inside a statement, a statement that starts after
  other code on the line, or a statement in a macro body that `syn` doesn't parse, has no such
  statement, so its unit stays one line.
* When the file failed to lex or parse, every unit stays one line, with no diagnostic.

Since `covers` checks the fn header of a diagnostic against a `Unit`'s lines, an extended unit also
covers every finding whose rule records a header (`errors-doc`, `symbol-order`, `type-params-doc`,
`trait-params-doc` and `tuple-returns-doc`) of an item nested in the statement.

`Suppressions::apply` drops every diagnostic that some suppression covers, marking each covering
suppression as used. Then it adds an `unused-suppression` for every unused suppression whose rules
are all enabled in this run, at the suppression's comment (for a region, its `allow-start`). The
invalid-suppression diagnostics are added after `apply`, so they can't be suppressed. The line
filter then runs on everything, so an unused or invalid suppression is reported only when its own
line is in range.

## Diagnostics and output

`src/diagnostic.rs` defines:

* `DiagnosticKind`: `Rule(RuleId)`, or one of the meta diagnostics `ParseError`,
  `InvalidSuppression` and `UnusedSuppression`. `name` gives the rule or meta name, and `code` the
  stable `Code`, which is `LNT001` to `LNT003` for the meta diagnostics. Meta diagnostics are always
  on, aren't selected by `--rule`, and can't be suppressed.
* `Position`: a 1-based line and column, with columns in Unicode scalar values. `proc-macro2`
  columns are 0-based scalar counts, so `syntax/span.rs` adds 1.
* `Diagnostic`: a kind, a position, a message, an anchor span, and an optional fn header.
  `Diagnostic::new` sets the anchor to the position's line. `with_anchor` and `with_fn_header` widen
  it.

The anchor span is used only by the line filter, and is never printed:

* `comment-greedy-wrap`: the flagged line and the next line.
* `errors-doc`: the whole fn, from its first attribute or doc line to its closing brace. A CI run
  then reports every `errors-doc` finding of any fn it touches, including a body change that makes
  the docstring stale.
* `type-params-doc`, `trait-params-doc` and `tuple-returns-doc`: the whole item, as
  `item_lines::of` finds it.
* `symbol-order`: the lines from the misplaced item through the item it should be placed next to,
  so a change anywhere between them reports it.
* Meta codes: their own line.

The fn header is used only by `allow` suppressions, as [Suppression
internals](#suppression-internals) describes.

`FileDiagnostic` pairs a diagnostic with its file path, as `source::discover` normalized it.
`sort_and_dedup` sorts by path, line, column, rule or meta name and message, and removes the
duplicates that would print the same line. Sorting by name rather than by code keeps the order the
output had before codes existed. `render` prints the text format, `<path>:<line>:<column>: <code>
<name>: <message>`, or a GitHub workflow command titled `<code> <name>`. In the GitHub format, `%`,
`\r` and `\n` are percent-encoded everywhere, and `:` and `,` are also encoded in the property
values.

## Line ranges and the diff filter

Line filters let CI lint only the changed lines.

`src/line_ranges.rs` defines `LineSpan`, an inclusive 1-based span, and `LineRanges`, a set of spans
with `insert`, `union` and `intersects(span)`. `LineRanges` parses `N[-M](,N[-M])*`, where a bare
`N` means `N-N`, and rejects `0`, reversed ranges and overflow.

`source.rs` turns the inputs into `SourceFile`s:

* `TargetSpec::from_str` reads `FILE:RANGES` only when the text after the last `:` has the ranges
  form. Otherwise the whole argument is a path, so a path with a colon still works.
* `source::discover` normalizes every path lexically (dropping `.` components), drops the files
  under an exclude by whole components, and merges the inputs of the same file with
  `LineFilter::union`. A file given once without ranges is `LineFilter::All`.
* A directory is walked in sorted order. Directories named `target`, hidden directories and
  directory symlinks are skipped. A file named explicitly is linted even inside them.
* `is_generated` looks for the word `@generated` in a plain `//` comment among the first five lines.
  This skips prost and tonic output, which says `// This file is @generated by prost-build.`. A doc
  comment that mentions the marker doesn't count.

`diff::parse` turns a unified diff into the changed lines on the new side of each `.rs` file:

* A `+++ b/<path>` line starts a file, and `+++ /dev/null` (a deleted file) starts one whose hunks
  are skipped. A path without the `b/` prefix, or a quoted path (`+++ "b/a b.rs"`), is invalid.
* A hunk header `@@ -a[,b] +c[,d] @@` selects lines of the current file, where `d` defaults to 1.
  With `d > 0`, it selects `c..=c+d-1`. With `d == 0`, a pure deletion after line `c`, it selects
  `max(c, 1)..=c+1`, the lines on both sides of the deleted text.
* A header outside a file, a new side that starts at line 0 with lines (`+0`, `+0,1`), and a number
  that overflows `usize` are invalid, so external input never panics.
* The hunk's content lines are counted against its header, so a content line that looks like a
  header (`+++ x`) stays in its hunk. Context lines of a diff made without `-U0` are selected, since
  the header's range covers them.
* Every other line is ignored.

The pure-deletion rule is why no further widening is needed. A deleted call bullet, a deleted
`foo()?;` line, or a deleted line that kept two comment paragraphs apart still selects a line of the
fn or comment it belonged to, and the anchor spans cover the rest.

## Testing

* Unit tests live in each module's `#[cfg(test)] mod tests`. A test module's `//!` doc names only
  the subject under test, never the cases.
* Classifiers are tested by tables, such as one test that classifies a sample body of every
  `LineKind`, including `#544)` and `<https://...>` as `Text`. `markdown/block_start.rs` has a test
  per construct, each in every `Preceding` it differs in, with the edge cases of the spec: an indent
  of 3 versus 4 columns, tabs, empty items, `1.` versus `2.`, and condition 6 versus 7 tags.
* Every `comment-greedy-wrap` exemption has a fixture that isn't flagged and a twin that is. The
  CommonMark-only kinds have only their row in the classification table.
* Every `errors-doc` finding kind has a minimal fixture that produces it, and a satisfied version
  that is clean. Each body-scan case and each keep rule of the reverse checks has its own test.
* `body.rs` tests each opaque-site kind at the fn's depth and in each nested scope kind, the sites
  that aren't opaque, the scopes that return an `Option`, the bindings that patterns hide, the
  in-place closures and awaited async blocks visited once at the fn's depth, and the descriptions.
  The traced sources each have a table test with their negatives: timed-out task handles, context
  arity, plain blocks and always-`Ok` values bound with `let`, constructor fn paths bound with
  `let`, operator errors, the `Ok(r)` of a timeout, and bound task results.
  `errors_doc_opaque/check.rs` tests the site findings, and `suppression.rs` every accepted and
  rejected form for a rule confirmed per statement. `tests/cli.rs` covers the confirmations end to
  end: one statement at a time, independent of `errors-doc`, unused after a rewrite, the rejected
  broad forms, `--rule` and `--skip-tests`, and `tests/cargo.rs` the `rules` and `skip-tests`
  settings.
* `driver.rs` tests the interactions of the pipeline: a lex failure, a `syn` failure in a run with
  and without `errors-doc`, a rule that skips test code dropping only its own findings, the anchor
  spans against line filters, suppressions ending paragraphs, and the lazy parse for `allow-item`.
* Every `symbol-order`, `type-params-doc`, `trait-params-doc` and `tuple-returns-doc` check and
  exemption has a fixture that produces it or is clean, in the rule's own unit tests.
  `doc/section.rs`, `doc/param_section.rs`, `syntax/types.rs`, `syntax/visibility.rs`,
  `syntax/crate_names.rs` and `syntax/doc_items.rs` have their own unit tests.
* `diagnostic.rs` freezes the code table: `codes_are_frozen` lists every `(code, name)` pair, so
  renumbering or reusing a code fails a test. Other tests check that the codes and names are unique,
  that each code is well-formed, and that each set is numbered from 1 without gaps.
* `diagnostic.rs` also tests that diagnostics at one position sort by name, not by code.
* The deprecation paths have no tests until a rule is deprecated. See [Deprecating a
  rule](#deprecating-a-rule).
* `tests/cli.rs` runs the built binary (`CARGO_BIN_EXE_yscope-linter`) on files each test writes
  under `CARGO_TARGET_TMPDIR`. It covers the output format and order, exit codes, the directory
  walk, `@generated` skipping, `--rule`, `--exclude`, the checked test code, `--skip-tests`,
  `--skip-tests=<ID>,...` and `--no-skip-tests`, the warning of `--include-tests`, `--diff -` and
  `--diff <FILE>`, including a diff that isn't UTF-8, `--format github` and `--version`.
* `cargo/metadata.rs` tests the package selection and the rejected manifest paths on hand-written
  `cargo metadata` output, `cargo/settings.rs` the parsing, the error context and the precedence of
  the settings, including a `skip-tests` boolean or list and the list replacing a lower level's, and
  `cli.rs` the settings of the command-line options, including the last of the `--skip-tests` and
  `--no-skip-tests` flags winning.
* `tests/cargo.rs` runs `CARGO_BIN_EXE_cargo-yscope-linter` with cargo's `yscope-linter` first
  argument on cargo workspaces that each test writes, so the real `cargo metadata` answers. It
  covers the default selection from the root and from a member, `-p`, `--workspace` and
  `--exclude-package`, a single package's targets and a custom target directory, the files outside
  every package and in nested packages, the settings' precedence and relative excludes, including
  `..` components and command-line excludes from a member directory, `skip-tests` overridden by
  `--skip-tests` and `--no-skip-tests`, a package's `skip-tests` list replacing the workspace's and
  an invalid entry in it, `--diff` limited to the selected packages and run from a member directory,
  relative paths in the GitHub format, and the fatal errors: a failing `cargo metadata`, a missing
  cargo, an invalid package or workspace setting and an unknown package.
* The repository lints itself, test code included, with `yscope-linter src tests` and with
  `cargo yscope-linter`, which must both be clean.

Before a release, run the tool on current y-scope/clp and y-scope/spider and triage every finding as
a true positive, a false positive (fix the tool, or add it to [Known limits](#known-limits)), or a
convention question. Seeding known misses (delete a call bullet, add a stale direct bullet,
under-fill a bullet continuation) and checking that each is caught, both with a full run and with
`--diff` on the seeding change, verifies the diff filter end to end.

## Known limits

Comments:

* Block doc comments (`/** */`, `/*! */`) aren't checked by `comment-greedy-wrap`. Comments inside
  `macro_rules!` bodies are lexed and checked like any others.
* Columns count Unicode scalar values, and a tab counts as 1. rustfmt-formatted code has no tabs in
  comments.
* Commented-out code or pseudo-code without a formula operator (`// return x;` followed by `// }`)
  may be flagged.
* A hanging-indent continuation (`// total = a + b +` followed by `// c + d`) starts a preformatted
  paragraph, so the pair isn't checked. Telling a hanging indent from an aligned list or diagram
  needs more than syntax.

What `errors-doc` checks:

* A file that `syn` can't parse gets no `errors-doc` check, only a `parse-error`.
* Return-type aliases not ending in `Result` (`type Fallible<T> = ...`) aren't recognized, so the fn
  isn't checked. Neither is an alias of `()` or a boxed future of `()` read as a return type that
  can't fail, so their `# Errors` sections aren't reported as stale.
* An `impl Future<Output = ..>` whose `Output` doesn't end in `Result` or whose body doesn't end
  with an `async` block, and `Pin<Box<dyn Future>>` and `Poll<Result>` returns, aren't scanned. For
  example, `components/spider-storage/src/cache/tree/control_block.rs` returns an `Output` alias.
* In a rule that skips test code, out-of-line test modules declared with `#[path]`, or inside an
  inline module of the parent, are checked as non-test code.
* `?` inside `assert!` arguments counts normally. It is rare outside tests, whose fns seldom have an
  `# Errors` section.
* The section's wording isn't read, so a section that states the fn never fails gets the intro
  finding when its body has an error source.

Errors the scan can't attribute:

* Macros whose tokens parse neither as expressions, statements nor the `select!` grammar
  (`tracing::info!(id = ?id, "..")`) hide their `?` and `Err(..)`. Their identifiers are only
  mentions, so a call bullet naming a call inside is stale. Each postfix `?` is an opaque site,
  which `errors-doc-opaque` reports, and its errors go under `Forwarded from values` beside the
  site's confirmation.
* A call of an upper camel case path is read as a constructor by its spelling, so as a closure's
  plain value it records nothing, also when it calls an upper camel case fn, a `const` fn pointer or
  a variant of an enum that wraps a `Result`. A constructor inside another call, as in
  `|| Box::new(Error::A(id))`, stays a call whose return type the scan can't read.
* The names of an `if let` or a `while let`, and of an `r @ Ok(..)` arm, get no call binding. A
  bare name pattern that names a constant or a unit variant, such as `CLOSED => ..`, is read as a
  binding of the whole value, so it gets one. After an arm that takes every error, a plain
  `r => r?` still forwards the call through `match_forwarding`, while other uses of `r` get no call
  binding.
* Errors flowing through variables other than call and error bindings (`Err(error)` outside
  match-forwarding, `self.reply.await?`, `x??` through a `JoinHandle`, `commit?` on a tuple binding,
  a variable reassigned after its `let`, a `select!` arm's binding) are opaque sites, not
  obligations.
* An `Err(..)` bound with `let` and returned later, or the `break Err(..)` value of a loop, isn't in
  a return position, so it records nothing.
* `?` in closures and async blocks records no obligation, by design. Their callees are nested
  callees, which only keep call bullets. A closure that a call in a return position runs in
  place is the exception.
* An in-place closure keeps its `?` sites and `return`s nested when its call isn't classified in a
  return position: when its result is bound and returned later (`let result = (|| ..)(); result?`),
  and when the call is under `.context(..)`, `.with_context(..)` or `.map_err(..)`, whose case only
  names the receiver's callee (`(|| ..)().context(..)?`), or in a `match` whose `Err(e)` arm wraps
  the error. Bindings store no syntax, so the first can't be deferred. Re-visiting the second would
  record a plain `Forward` where the adaptor makes the error an `Either`.
* The async exclusion of in-place closures is syntactic: a closure is async when it is `async` or
  its body is an async block, also behind future wrappers (`is_async_closure`). A closure whose
  value is any other future, such as `(|| load())().await?`, runs in place, and its value is
  classified as the future itself. The async block of `|| pin!(async { .. })` is `Owned`, so the
  closure runs in place and its value is an opaque site; `pin!` pins its future in place, so a
  closure can't return it anyway.
* The future wrapper case of `classify_fallible` classifies the wrapped future without the
  `.await` around the wrapper. The cases that check for an `.await` peel the wrappers themselves
  (`traced_join`, `is_awaited_spawn`), and an awaited wrapped `.collect()` is classified as awaited,
  but a tail opaque site behind a wrapper, such as a tail `Box::pin(self.fut).await`, is at the
  start of the wrapped value and described by it, `self.fut`, not by the whole expression.
* `IN_PLACE_FNS` is matched by last segment, so any fn named `scope` or `block_in_place` whose only
  argument is a closure runs it in place, `crossbeam::scope` included, whose `Err` is a panic
  payload. Method forms (`pool.scope(..)`, `span.in_scope(..)`) don't run in place, but their
  closures are unwrapped as closures passed to a call when the call is in a return position.
* A call of a `let` closure that isn't unwrapped, under an error adaptor at the call or in a
  scrutinee (`let create = |d| create_dir_all(d).context(..); create(a).map_err(E::Io)?`), keeps
  only the `tail_callee` of the closure's body, without the body's own adaptor, which the adaptor at
  the call then maps. The body's `?` sites, `return Err(..)`s and anyhow macros stay nested, as
  those of a closure that runs in place under an adaptor do.
* A `match` that wraps the error of a call of an unwrapped `let` closure, as in
  `match inner(1) { Err(e) => Err(E::W(e)), .. }`, records only an `Either` of the closure's
  `tail_callee` (`wrap_binding`), as for a closure that runs in place, so the body's other exits
  aren't required.
* The first call of a `let` closure that records its exits is the first in scan order, not source
  order: the fn's tail is classified after its statements are visited.
* Mappers and constructors defined in another file, or more than one helper level deep, are
  `EitherUnknown`, whose call bullet takes any linked `as` clause.
* A pass-through or error-building helper is recognized only by the location, signature and body of
  [Helper and pass-through resolution](#helper-and-pass-through-resolution). Any other helper is a
  mapper of the call whose error it is given, or gives only its return type, so an `async` helper or
  a `self.` method needs the call's `as` clause, and a builder that a trait declares gives no
  variant. A resolved mapper's targets are only the errors it builds (`resolve_helper` keeps a
  passed-on parameter as a value, which `into_resolved_errors` drops), so a mapper that hands most
  errors back unchanged still requires exactly its built errors as `as` targets.
* Whether the file declares a builder (`is_declared_in_file`) is decided by the call's spelling: a
  derived, trait-provided or macro-generated `Type::default()` of a type of the file is a
  `ReturnedFrom`, and `module::f(..)` is a helper whenever the file has a free fn `f` anywhere. A
  method that builds an error, a `T::new()` of a type parameter, a `let f = Type::ctor;` binding and
  a same-file helper or `let` closure that calls a builder of another file keep their old reading,
  including the any-head `HelperError`. A builder bullet in a trait method declaration's contract
  isn't compared, since `contract_findings` reads `direct_bullets` only.
* `From` conversions declared in another file aren't resolved. A variant converted into a wrapper
  enum by `.into()` or `?` is the inner variant, and a forwarded call's converted error is a
  `Forward` of the callee.

Matching:

* Name collisions (two different `send` methods) let one bullet satisfy both.
* Helpers of the same name in several impls of the file are narrowed by owner. When nothing fits,
  every fn of that name is merged.
* Renamed imports and aliases from another file, and a trait method called through a type whose
  trait the file names more than once, give a missing and stale pair.
* Only the `sqlx` builder fns of `BUILDER_FNS` are known, so a method on another builder matches by
  last segment only.
* A task that runs a fn named by an unqualified path that `free_fns` doesn't find
  (`spawn_blocking(imported_fn)`) is `TaskSource::Unknown`, an opaque site. A future or a fn passed
  by name to `timeout(..)` or an in-place fn (`timeout(d, fut).await??`, `block_in_place(compute)`)
  isn't seen through, so the call forwards `timeout` or `block_in_place`, and the outer `?` of
  `timeout(d, fut).await??` is an opaque site.
* Scope is read from inline modules only: `free_fns_in_scope` takes a fn of an enclosing module
  without a `use super::*;`, doesn't follow a `use` of a nested module's fn, and takes a fn item in
  another fn's body as in scope module-wide. `select!` arm bindings aren't in `value_origins`, so
  they don't shadow a same-file fn.
* An inner-first bullet for an error that a closure passed to a call builds and the call's adaptor
  maps, ``[`Inner::X`], as [`Error::A`]`` for
  `retry(|| Err(Outer::V(Inner::X))).map_err(Error::A)?`, names the mapping's target in its `as`
  clause, not the error, so `report_inner_first_bullets` doesn't match it. The error is missing at
  the closure's `Err`, and the bullet is reported as data of `Outer::V`, without the inner-first
  suggestion.
* Data is followed only through value positions, so a head for data bound with `let` first, passed
  through a call, a method or a macro, or written in a constructor whose spelling is no error the fn
  builds anywhere is kept as a mention, and isn't reported. The data of a constructor that the fn
  builds as an error is that error's data wherever it's written.
* A call of a closure's own parameter inside a closure that is part of the fn
  (`let run = |cb: &dyn Fn() -> Result<..>| cb(); run(&|| load())`) is a forward of `cb`, since
  `path_callee` names any called path, which no bullet can link.
* A call bullet for a task fn whose handle the fn receives, or for the future of a `select!` arm or
  of `tokio::join!(..)`, is stale, since the body forwards no call of it: its errors reach the fn as
  a value, and go under `Forwarded from values`. Spawned tasks are traced only through a
  one-argument spawn call or a `let` binding of one, in the same fn; a `match` on the handle, a
  `match` on a bound result of a task that runs a scope (`scope_result_bindings` holds no call
  binding for `match`), a binding of a timeout's result that still holds the join result
  (`let joined = timeout(d, h).await?;`), and a multi-argument spawn such as
  `Retry::spawn(strategy, || ..)` aren't. A custom one-argument `spawn` is traced as a task.
* Two timeout recognizers coexist: the strict `timed_out_future`, for joins and `Ok(r)` patterns,
  and the loose `chain_root` lookup of `classify_inner_try`, kept as its fallback so that nothing
  that passed before changes. They differ for forms such as `timeout(d, f).await.map(g)??`.
* The `Ok(r)` of a timeout is read only directly on the timeout in a `match`, `if let` or
  `while let`: not a nested pattern (`Ok(Ok(v))`), a `let`-`else`, a `.map(..)` on the scrutinee, or
  a binding of the timeout's result.
* `builds_own_error` is conservative: an operator `Err(..)` in a closure, a task, a `let` closure
  called by name or the async block of a timeout matched with `Ok(r)` stays opaque, although its
  type may be fixed there too, and its only spelling is the fn's error type, so a variant head
  doesn't document it, while the method form `Err(a.add(b))` accepts any head of the type.
* A constructor fn bound with `let` is recognized by spelling (`is_type_constructor_path`), so
  `let load = Config::load; Err(load(x))` is read as building a `Config`.
* `.context(x)` with one argument is read as anyhow's, whatever the receiver's type: arity is the
  only test.
* Plain blocks, always-`Ok` values and operator expressions are followed only through a `let`
  without `mut`; `in_place_bindings` isn't cleared by `record_assignment`, so a reassignment of an
  in-place binding isn't seen.
* Closures and async blocks inside macro bodies aren't in `scope_index`, so they aren't unwrapped
  when passed to a call, such as one in a `select!` arm. A `let` closure passed or called by name is
  visited with the bindings in effect at the call, and a shadowed binding that names the closure
  being unwrapped in its own body falls back to its `tail_callee`, so the earlier closure of that
  name is missed. Only `let name = <fn path>;` binds a fn path: an alias of a callable parameter or
  of a `let` closure is followed nowhere and forwards the alias, a binding of a fn path passed by
  name (`.map(read)`) names no callee, and a name that `value_origins` misses, such as one a
  `select!` arm binds, is taken as a fn path. An async block bound with `let` and passed by name
  (`let fut = async { .. }; call(fut)`) isn't unwrapped, since only closures have `let` bindings
  that keep their position, so its calls are nested callees.
* The heuristic of [Closures passed to calls](#closures-passed-to-calls) assumes that a function
  passes the errors of the closure it is given on unchanged. A function that wraps, replaces or
  swallows them gives wrong obligations, which a statement-level `allow(errors-doc)` suppresses. A
  closure whose value is a non-`Result` value of a call that the file doesn't declare, such as the
  predicate of `retry_if(.., |e| e.is_transient())`, is asked for a bullet or a declared return
  type, as [Closure values](#closure-values) describes. Return types are read by syntax, file-wide
  and without following aliases, so an imported alias of `Result` whose name doesn't end with
  `Result` reads as no `Result`, and an inherent fn of an unrelated type with the same last segment
  is a candidate.
* The opaque sites are found syntactically, so their limits are those of the body scan. A closure
  or async block whose value is a plain `Result` variable records no site, a nested scope's
  `Option` type is known only from a written return type, a `Some(..)` or `None` value or the
  method it is passed to, and origins follow the name bindings. See [Known limits and when to
  suppress](rules/errors-doc-opaque.md#known-limits-and-when-to-suppress) of `errors-doc-opaque`.
* The inherent fns of the [recursion rule](#callees) are found by the last segment of the impl's
  self type, file-wide, including nested modules and `#[cfg(test)]` code. So an inherent fn of an
  unrelated type with the same last segment makes a trait impl's same-name call a forward.
* A trait impl whose self type isn't a path (`&Client`, tuples, slices, `dyn Trait`) or is a type
  parameter of the impl keeps the recursion rule, although auto-deref may reach an inherent fn.
* A wrapper self type such as `Box<Client>` is looked up as `Box`, so its same-name `Self::` call is
  a possible forward, although Rust resolves it to the trait method.
* Method syntax ignores receiver kinds, so `self.m()` counts as a call of an inherent `m` even when
  Rust's method probe picks the trait method, such as for an inherent `fn m(self)` or a `self:
  Arc<Self>` receiver.
* In the possible case, a bullet that names the trait's method (`` [`Submitter::submit`] ``) is
  kept too, since the trait's name is a name of `Self`.
* `<Self>::m(..)` without a trait has no qualifier, so it forwards `m`.

What `symbol-order` checks:

* Crate-local traits are recognized by syntax only. A trait imported through a glob (`use
  super::*`), re-exported under another name in another file, or reached through a `use` that names
  a crate-local module of another file is external.
* `use` and inline modules are scoped file-wide, not per module, when `CrateNames` collects
  crate-local names.
* An impl block whose self type is a qualified path, a type alias or a generic parameter is exempt,
  even if it is placed far from its type.
* Lexicographically smallest kept items may flag an old item rather than the one a change inserted:
  inserting a private fn between two `pub` fns flags the later `pub` fn. The anchor span still
  covers the inserted lines.
* Items generated by macros are invisible, and macro invocations are exempt.

What `type-params-doc` and `trait-params-doc` check:

* Sections are recognized by their exact title, so a misspelled title (`# Type parameters`, `#
  Arguments`) is neither checked nor reported.
* A docstring built only from `#[doc = include_str!(..)]` counts as undocumented.
* Bullet order isn't checked.

What `tuple-returns-doc` checks:

* The return type is read as written, so a tuple behind a type alias isn't seen, and any path whose
  last segment ends with `Result` is taken as a `Result` with its `Ok` type first.
* Only the number of top-level bullets is checked, not their wording or their order.
* An element list indented deeper than a later bullet of the section is grouped as prose, since the
  top-level indent is the section's smallest bullet indent. The fn then gets a "no list follows the
  `# Returns` intro" finding, or only the intro finding if the intro is also wrong.
* A continuation line indented less than its bullet's content indent, such as a lazy continuation
  at the bullet's indent or a line indented two spaces under `1. `, starts a prose paragraph in
  `DocSection::content`, although CommonMark continues the bullet. That raises `num_prose_before`
  for the later bullets, so they aren't counted and the fn may get a count finding it doesn't
  deserve. The grouping is shared with `errors-doc`, so it isn't changed for this rule.

Input:

* Quoted paths in `--diff` input (names with spaces or non-ASCII bytes) are an invalid argument.

Cargo mode:

* A target whose source file is outside its package directory (`[lib] path = "../shared/lib.rs"`)
  isn't linted.
* `.gitignore` isn't read. A package directory's untracked `.rs` files are linted, so a workspace
  whose root is also a package lints every untracked file under the root that isn't in another
  package, the target directory or a hidden directory.
* `-p` takes a package name only, not a package ID spec (`name@version`) or a glob.

## Rejected alternatives

* Keeping a trailing-`:` boundary, everywhere or in plain `//` comments only. The boundary would
  hide real misses, such as `// There should be 3 submissions:` followed by a short sentence in
  `components/log-ingestor/tests/test_compression_listener.rs`. The only false positive it prevented
  is a formula line after a colon, which `Formula` exempts on its own.
* Keeping a hard-break `\` boundary. The only `\` line ending in the y-scope code is in an already
  preformatted ASCII tree. An earlier `Html` line kind, matched on a leading `<`, misfired on
  `<https://...>` autolinks. `Html` is back as the classifier's HTML block start conditions, which
  autolinks don't meet.
* Splitting the next line into words at whitespace everywhere, code spans and links included. The
  rule then asked to pull up the first half of a code span, such as `` `AsyncFnOnce() `` from
  `` `AsyncFnOnce() -> DbConnectorType` ``, which leaves the span split across lines: unreadable,
  and not found by a search for the whole span.
* Tokenizing each line on its own. A code span or a link that already spans two lines would then be
  two runs of plain text, and the split that the rule exists to prevent would go unreported.
* Leaving split tokens in list items unreported, since rustfmt fills list items at whitespace. The
  rule stays strict there, as it does for the fields that rustfmt wraps one column early, and its
  message asks to reword the item.
* Asking for the first word only, and leaving the Markdown check to the reader. A move that turns
  the rest of the line into a block can't be applied, so the rule would ask for a fill it then
  rejects, or worse, one that changes the docs.
* Dropping the `#[cfg(test)]` skip. It is kept behind `--skip-tests`, and the inconsistency between
  inline and out-of-line modules is fixed by the parent-file lookup instead. Integration test crates
  under `tests/` are neither, so their helpers stay checked, which is why pattern-taking macros are
  handled.
* Keeping a bullet that lists several callees. One bullet per callee lets each carry its own `as`
  clause.
* Checking `as` targets against implicit `?` conversions. It needs the callee's error type and the
  `From` impls of other files, and a plain `call()?` may convert nothing, so an `as` the rule
  can't check would read as checked.
* One bullet per mapping of a callee, or an `as` clause that lists every mapping's targets joined
  with `or` when a callee's errors leave in more than one way. The first documents one callee
  several times; the second reads as one mapper that builds several variants, and can't say which
  forwards are unmapped. The maintainer chose no `as` clause, with free text for the mappings.
* Deciding second bullets by a shared pairing, two bullets that pair with a common obligation. A
  one-segment unresolved call pairs with any bullet of its name, so ``[`a::load`]`` and
  ``[`b::load`]`` would be duplicates beside `a::load()` and a glob-imported `load()`. Duplicates
  are decided by resolved paths only, and bullets that share an obligation fall under the shared
  rule instead.
* Requiring `as` in an `anyhow` fn for the conversions that a non-`anyhow` fn requires it for. Every
  error of an `anyhow` fn reaches its caller as an `anyhow::Error`, so the clause could only say
  ``[`anyhow::Error`]``, or name a type the caller sees only through it.
* An `as` clause that lists a mapper's targets joined with `or`, as in
  ``as [`Error::A`] or [`Error::B`]``, for a closure or a mapper fn with more than one target. It
  can't name a passed-on or converted branch, so it read as true when it wasn't, and it is a second
  format beside the free text of a callee mapped more than one way. The maintainer chose no `as`
  clause for any mapping with more than one target, with free text for the targets.
* A finding per target, a `Forward` or an `Either` for each error a mapper builds. One callee would
  get several obligations of one mapping, and the group rule makes it mixed anyway.
* Naming a conversion branch's target in the ways a finding lists, such as
  ``converted into [`Error`]``, beside the errors a mapper builds. A branch that passes the error on
  or calls an unresolved mapper has no nameable target, so the branches the rule can't name count
  as one target, ``mapped another way``, and a conversion is one of them.
* Keeping an ``[`anyhow::Error`]`` head as the documentation of a context on a call in an `anyhow`
  fn, since the receiver may be an `Option`. One head then stood for every context of the fn, also
  for calls whose `Result` errors the fn forwards, while the head was written for a `bail!` or an
  `ensure!`. A context on a call is a forward, whose bullet stands for the `None` case.
* Reading an error factory's `return` values as a mapper's are. It would change which errors a
  factory builds in `Err(..)` and `.ok_or_else(..)`, which is out of the scope of the `as` rule, so
  a factory's `return` stays unread, as a known limit.
* Treating a tail call as not forwarding. A tail call returns the callee's `Result`, so its errors
  leave the fn as they do with `?`. The false positives of tail calls such as
  `OnceCell::get_or_try_init(Self::init)` were the callee's own: `get_or_try_init` forwards the
  errors of `Self::init`, so its bullet documents the call.
* Taking an argument passed by name, such as the `Self::init` of `get_or_try_init(Self::init)` or a
  callable parameter, as another spelling of the call. One bullet for the argument then documented
  the whole call, the callee was never required, and a predicate such as the `is_ok` of
  `retry(3, grpc_call, is_ok)` documented `retry`. The callee's own docs cover what it does with
  its arguments, and a closure passed in its place keeps the argument's errors documentable.
* Requiring the calls inside a closure passed to a helper. `?` in a closure belongs to the closure,
  unless the helper is one of the `IN_PLACE_FNS`, which return the closure's value. The closure's
  built errors document the helper call instead, and its calls keep `Forwarded from calls` bullets
  as nested callees.
* Skipping the nested-scope depth for every in-place closure in the visitor. A closure called on the
  spot and handled locally, `let r = (|| ..)(); if let Err(e) = r { warn!(..) }`, is the try-block
  idiom, and its `?` sites would then become obligations of the fn. The second visit is driven by
  classification in a return position instead.
* Peeling future wrappers by rewriting a clone of the expression before `classify_fallible`, with
  every wrapper replaced by its future. Each case would then run on owned clones, the texts of tail
  sites would change, and the other callers of `callee_of`, such as `timeout(..)`, `block_on(..)`,
  `try_join!` and a closure's `tail_callee`, would still see the wrappers. Peeling where callees,
  bound calls and adaptors are named reaches them all.
* Resolving `From` conversions across files. It needs module resolution, which is a non-goal.
  Same-file conversions cover the false positives seen, and an explicit conversion's `as` clause
  accepts any variant of its target type.
* Keeping bullets beside opaque sites, as the reverse checks did before phase B of #23: an
  unresolved mapper kept every direct bullet, an opaque source kept the heads that name error types,
  and a mentioned or file-called function kept its call bullet. The errors of an opaque site go
  under `Forwarded from values` instead, whose presence `errors-doc-opaque` checks, so a bullet kept
  for them would document them twice, in a subsection whose checks it escapes.
* Keying the presence of `Forwarded from values` on any opaque site at the fn's own depth. An
  unconfirmed site isn't reviewed yet, and a reviewer may rewrite it with a mapper rather than
  document it, so only a confirmed site requires the subsection.
* Confirming opaque sites with a fn-header `allow`, `allow-item`, a region, `allow-file` or a set
  prefix. A header `allow`, an `allow-item`, a region or an `allow-file` confirms all sites at once,
  and a set prefix confirms them without naming the rule, which defeats a per-site review. Only a
  statement-level `allow` that names `errors-doc-opaque` confirms a site.
* Pairing a converted foreign error with any unmatched own-type direct bullet. It accepted any
  unrelated `Error::*` bullet and kept every such bullet from going stale, so one conversion
  silenced the section.
* Pairing any two qualified paths with the same last segment in the loose pass. It accepted a
  call bullet that names the wrong function, such as `` [`Cache::load`] `` for
  `Storage::load()?`. The loose pass needs a trait or an alias to link the qualifiers.
* Checking more `impl Future` shapes. `Output` is often an alias that doesn't end in `Result`, so
  the gain is small.
* Checking `Option<(A, B)>` in `tuple-returns-doc`, with `A tuple containing:` for the `Some` case.
  The rule's convention covers tuples and `Result`s of tuples only, and other wrappers stay
  unchecked.
* Requiring nested bullets for a nested tuple element, such as `(A, (B, C))`, in
  `tuple-returns-doc`. The rule requires one top-level bullet per outer element, and allows nested
  bullets for the inner elements without requiring them.
* A `--targets-from` input beside `--diff`. `--diff` covers CI, including pure deletions, and
  `FILE:RANGES` targets cover ad hoc use.
* Positional targets in cargo mode, intersected with the packages' files. The path mode already
  lints given files, and the intersection would have to define which package's settings a file
  outside every package gets. `--diff` is the narrowing that CI needs.
* Naming the package exclusion `--exclude`, as cargo does. It would change the meaning of the
  existing `--exclude <PATH>` between the two binaries.
* Warning, as cargo does, about an `--exclude-package` name that matches no member. A typo would
  then lint the package it meant to skip, with only a warning that CI doesn't fail on.
* Overriding excludes by precedence, like the other settings. A package that excludes its generated
  module would then drop the workspace's excludes, which can point into any package.
* Reading `Cargo.toml` settings in the path mode. A path target has no package, and a file's nearest
  `Cargo.toml` isn't necessarily its package's, so the path mode stays free of cargo.
* Skipping test code by default, with `--include-tests` to check it. The y-scope guides apply to
  test code too, and a skip that is on by default hides findings that nobody asked to hide.
* One `--skip-tests[=<BOOL>]` flag with an optional value. `--no-skip-tests` beside it is the form
  clap and cargo users know for a boolean, and the optional value is the list of rules instead.
* A separate repeatable flag for the list, such as `--skip-tests-for <RULE>`. It would be a fourth
  flag for one setting, and would need its own rule for how it combines with `--skip-tests` and
  `--no-skip-tests`. `--skip-tests=<ID>,...` mirrors the `skip-tests` setting, which is a boolean or
  a list.
* Adding up `skip-tests` lists across levels, as `excludes` do. A package's list replaces the
  workspace's, as `rules` does, so the package's table says in full which rules skip its test code.
  An exclude is a path that can point into any package, which is why excludes add up.
* Two per-rule `bool`s, whether a rule has a test-code mode and its default. A rule without a
  test-code mode would still declare a default that nothing reads. One `TestCodeMode` rules that
  combination out, and its exhaustive match still makes every rule, including a future one, decide.
* Keeping `include-tests` as a deprecated setting. No release read it, so there is no `Cargo.toml`
  to migrate, and a second key for one setting would need its own precedence rule.
* Making `--include-tests` act as `--no-skip-tests`. No release read settings, so the flag had no
  setting to override, and as a no-op it keeps the output of every released invocation.

## Open questions

* `_`-prefixed trait method parameters. `trait-params-doc` requires a bullet for `_context` as for
  any named parameter. If CLP and Spider treat such parameters as undocumented by convention, they
  could join `_` in being skipped.
* Non-canonical parameter bullets. A few existing sections write ``* [`TypeMarker`]: ...``. The
  param-doc rules report them; if that is too strict, `NonCanonicalBullet` could be dropped while
  the name still counts.

* Public facades that list leaf variants. `components/spider-client/src/client.rs` documents the
  leaf `ClientError` variants of each delegated call instead of forwarding the call. The format
  treats that as an exception the fn declares with `allow-item(errors-doc)` and a reason, since
  telling a crate-private callee apart needs module and visibility resolution. Such a fn gets a
  stale finding per variant and a missing finding per call.
* A `NOTE:` paragraph followed by an unrelated sentence.
  `components/spider-storage/src/cache/job.rs` has a `// NOTE:` paragraph followed, with no blank
  line, by a sentence about `AcqRel`. The tool treats them as one paragraph and flags the short
  line. The fix in the code is a blank `//` line between them. It is open whether that is the
  intended convention, or whether a tagged paragraph should end before such a sentence.
