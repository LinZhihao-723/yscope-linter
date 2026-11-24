//! End-to-end tests of the `yscope-linter` binary.

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use support::INVALID_SUPPRESSION;
use support::TEST_FN_WITH_A_STALE_FORWARD;
use support::stdout_lines;
use support::test_directory;
use support::write_file;

/// Runs the binary in `directory` with `args`, feeding `stdin` to it.
///
/// # Returns
///
/// The finished process's output.
fn run(directory: &Path, args: &[&str], stdin: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yscope-linter"));
    command.args(args);
    support::run_command(command, directory, stdin)
}

#[test]
fn clean_directory_exits_zero_with_empty_stdout() {
    let directory = test_directory("clean_directory_exits_zero_with_empty_stdout");
    write_file(&directory, "src/lib.rs", "// A comment.\nfn f() {}\n");
    let output = run(&directory, &["src"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "yscope-linter: 0 diagnostics in 1 file checked, 0 generated files skipped\n"
    );
}

#[test]
fn diagnostics_are_sorted_and_exit_one() {
    let directory = test_directory("diagnostics_are_sorted_and_exit_one");
    write_file(&directory, "b.rs", INVALID_SUPPRESSION);
    write_file(
        &directory,
        "a.rs",
        &format!("fn f() {{}}\n{INVALID_SUPPRESSION}\n{INVALID_SUPPRESSION}"),
    );
    let output = run(&directory, &["."], "");
    assert_eq!(output.status.code(), Some(1));
    let message = "LNT002 invalid-suppression: malformed suppression; expected `// yscope-linter: \
                   allow(<rule-id>[, <rule-id>]...): <reason>`";
    assert_eq!(
        stdout_lines(&output),
        [
            format!("a.rs:2:1: {message}"),
            format!("a.rs:4:1: {message}"),
            format!("b.rs:1:1: {message}")
        ]
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "yscope-linter: 3 diagnostics in 2 files checked, 0 generated files skipped\n"
    );
}

#[test]
fn directory_walk_skips_target_hidden_and_generated_files() {
    let directory = test_directory("directory_walk_skips_target_hidden_and_generated_files");
    write_file(&directory, "target/skipped.rs", INVALID_SUPPRESSION);
    write_file(&directory, ".hidden/skipped.rs", INVALID_SUPPRESSION);
    write_file(
        &directory,
        "src/generated.rs",
        &format!("// @generated\n{INVALID_SUPPRESSION}"),
    );
    write_file(&directory, "src/notes.txt", INVALID_SUPPRESSION);
    write_file(&directory, "src/checked.rs", INVALID_SUPPRESSION);
    let output = run(&directory, &["."], "");
    let paths: Vec<_> = stdout_lines(&output)
        .into_iter()
        .map(|line| {
            line.split(':')
                .next()
                .expect("a diagnostic has a path")
                .to_owned()
        })
        .collect();
    assert_eq!(paths, ["src/checked.rs"]);

    let output = run(&directory, &["target/skipped.rs", ".hidden/skipped.rs"], "");
    assert_eq!(stdout_lines(&output).len(), 2);
}

#[test]
fn rule_selection_hides_unused_suppressions_of_disabled_rules() {
    let directory = test_directory("rule_selection_hides_unused_suppressions_of_disabled_rules");
    write_file(
        &directory,
        "a.rs",
        "// yscope-linter: allow(errors-doc): reason\nfn f() {}\n",
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:1:1: LNT003 unused-suppression: this suppression of errors-doc covers no \
             finding on line 2; remove it"
        ]
    );

    let output = run(&directory, &["--rule", "comment-greedy-wrap", "a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn width_flag_changes_the_fill_threshold() {
    let directory = test_directory("width_flag_changes_the_fill_threshold");
    write_file(&directory, "a.rs", "// aaaa\n// bbb\n");
    let output = run(&directory, &["--width", "10", "a.rs"], "");
    assert_eq!(output.status.code(), Some(0));

    let output = run(&directory, &["--width", "11", "a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:1:1: DOC001 comment-greedy-wrap: line is 7 columns wide and the next line's \
             first word `bbb` (3 columns) fits within 11; move it up"
        ]
    );
}

#[test]
fn test_fns_are_checked_unless_tests_are_skipped() {
    let directory = test_directory("test_fns_are_checked_unless_tests_are_skipped");
    write_file(&directory, "a.rs", TEST_FN_WITH_A_STALE_FORWARD);
    let expected_lines = [
        "a.rs:7:1: DOC002 errors-doc: \"Forwards [`load`]\" names a function whose errors \
         `checks` never forwards",
    ];
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(stdout_lines(&output), expected_lines);

    let output = run(&directory, &["--skip-tests", "a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn include_tests_flag_has_no_effect_but_a_deprecation_warning() {
    let directory = test_directory("include_tests_flag_has_no_effect_but_a_deprecation_warning");
    write_file(&directory, "a.rs", TEST_FN_WITH_A_STALE_FORWARD);
    let output = run(&directory, &["--include-tests", "a.rs"], "");
    assert_eq!(
        stdout_lines(&output),
        stdout_lines(&run(&directory, &["a.rs"], ""))
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "yscope-linter: warning: `--include-tests` is deprecated and has no effect, since test \
         code is checked by default; remove it\nyscope-linter: 1 diagnostic in 1 file checked, 0 \
         generated files skipped\n"
    );
}

#[test]
fn syntax_tree_rules_skip_out_of_line_test_modules_only_if_tests_are_skipped() {
    let directory =
        test_directory("syntax_tree_rules_skip_out_of_line_test_modules_only_if_tests_are_skipped");
    write_file(&directory, "src/lib.rs", "#[cfg(test)]\nmod tests;\n");
    write_file(
        &directory,
        "src/tests.rs",
        concat!(
            "/// A wrapper.\n",
            "pub struct Wrapper<T>(T);\n",
            "pub trait Store {\n",
            "    /// Loads.\n",
            "    fn load(&self, key: u8);\n",
            "}\n",
            "fn a() {}\n",
            "pub fn b() {}\n",
            "/// Counts.\n",
            "fn count() -> u8 { 1 }\n",
        ),
    );
    let output = run(&directory, &["--skip-tests", "src"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    let output = run(&directory, &["src"], "");
    assert_eq!(
        stdout_lines(&output),
        [
            "src/tests.rs:1:1: DOC003 type-params-doc: struct `Wrapper` has generic parameters \
             but no `# Type Parameters` section; add one with a bullet for each of `T`",
            "src/tests.rs:4:5: DOC004 trait-params-doc: trait method `load` has parameters but no \
             `# Parameters` section; add one with a bullet for each of `key`",
            "src/tests.rs:8:1: ORG001 symbol-order: pub fn `b` should come after pub trait \
             `Store`: pub items come before private items",
            "src/tests.rs:9:1: DOC005 returns-doc: fn `count` returns a value but its docstring \
             has no `# Returns` section; add one",
        ]
    );
}

#[test]
fn undecidable_test_module_is_one_parse_error_that_names_the_asking_rules() {
    let directory =
        test_directory("undecidable_test_module_is_one_parse_error_that_names_the_asking_rules");
    write_file(&directory, "dir/mod.rs", "fn broken( {}\n");
    write_file(&directory, "dir/child.rs", "fn f() {}\n");
    let problem = "dir/child.rs:1:1: LNT001 parse-error: can't tell whether this file is a \
                   `#[cfg(test)]` module: syn failed to parse `dir/mod.rs` (cannot parse string \
                   into token stream);";
    assert_eq!(
        stdout_lines(&run(&directory, &["--skip-tests", "dir/child.rs"], "")),
        [format!(
            "{problem} errors-doc, returns-doc, symbol-order, trait-params-doc, type-params-doc \
             check it as non-test code"
        )]
    );
    assert_eq!(
        stdout_lines(&run(
            &directory,
            &["--skip-tests", "--rule", "errors-doc", "dir/child.rs"],
            ""
        )),
        [format!("{problem} errors-doc checks it as non-test code")]
    );
    assert_eq!(
        stdout_lines(&run(&directory, &["dir/child.rs"], "")),
        Vec::<String>::new()
    );
}

#[test]
fn line_ranges_and_excludes_filter_files_and_lines() {
    let directory = test_directory("line_ranges_and_excludes_filter_files_and_lines");
    let source_text = format!("{INVALID_SUPPRESSION}\n\n{INVALID_SUPPRESSION}");
    write_file(&directory, "a.rs", &source_text);
    write_file(&directory, "excluded/b.rs", INVALID_SUPPRESSION);

    let output = run(
        &directory,
        &[
            "a.rs:3-4",
            "a.rs:10",
            "excluded/b.rs",
            "--exclude",
            "./excluded",
        ],
        "",
    );
    let lines: Vec<_> = stdout_lines(&output)
        .into_iter()
        .map(|line| {
            line.split(": ")
                .next()
                .expect("a diagnostic has a location")
                .to_owned()
        })
        .collect();
    assert_eq!(lines, ["a.rs:4:1"]);

    let output = run(&directory, &["a.rs:3-4", "a.rs"], "");
    assert_eq!(stdout_lines(&output).len(), 2);
}

#[test]
fn diff_input_selects_changed_lines_and_respects_excludes() {
    let directory = test_directory("diff_input_selects_changed_lines_and_respects_excludes");
    write_file(
        &directory,
        "a.rs",
        &format!("{INVALID_SUPPRESSION}\n{INVALID_SUPPRESSION}"),
    );
    write_file(&directory, "b.rs", INVALID_SUPPRESSION);
    let diff_text = "\
--- a/a.rs
+++ b/a.rs
@@ -3,2 +2,0 @@
-// deleted
-// deleted
--- a/b.rs
+++ b/b.rs
@@ -1 +1 @@
-old
+// yscope-linter: allow(errors-doc)
";
    let output = run(&directory, &["--diff", "-", "--exclude", "b.rs"], diff_text);
    let lines: Vec<_> = stdout_lines(&output)
        .into_iter()
        .map(|line| {
            line.split(": ")
                .next()
                .expect("a diagnostic has a location")
                .to_owned()
        })
        .collect();
    assert_eq!(lines, ["a.rs:3:1"]);
}

#[test]
fn diff_with_non_utf8_content_lines_selects_its_changed_lines() {
    let directory = test_directory("diff_with_non_utf8_content_lines_selects_its_changed_lines");
    write_file(&directory, "a.rs", INVALID_SUPPRESSION);
    let diff_bytes = [
        b"--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old \xff\n+".as_slice(),
        INVALID_SUPPRESSION.as_bytes(),
    ]
    .concat();
    fs::write(directory.join("change.diff"), &diff_bytes).expect("failed to write the diff");

    let output = run(&directory, &["--diff", "change.diff"], "");
    assert_eq!(output.status.code(), Some(1));
    let file_lines = stdout_lines(&output);

    let mut command = Command::new(env!("CARGO_BIN_EXE_yscope-linter"));
    command.args(["--diff", "-"]);
    let output = support::run_command(command, &directory, &diff_bytes);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout_lines(&output), file_lines);
    assert_eq!(file_lines.len(), 1, "{file_lines:?}");
    assert!(
        file_lines[0].starts_with("a.rs:1:1: LNT002 "),
        "{file_lines:?}"
    );
}

#[test]
fn diff_that_deletes_a_forwards_bullet_reports_the_missing_forward() {
    let directory =
        test_directory("diff_that_deletes_a_forwards_bullet_reports_the_missing_forward");
    write_file(
        &directory,
        "src/lib.rs",
        "/// Loads.\n///\n/// # Errors\n///\n/// Returns an error if:\n///\n/// * Forwards \
         [`open`]'s return values on failure.\npub fn load() -> Result<(), E> {\n    open()?;\n    \
         read()?;\n    Ok(())\n}\n",
    );
    let diff_text = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -8 +7,0 @@
-/// * Forwards [`read`]'s return values on failure.
";
    let output = run(&directory, &["--diff", "-"], diff_text);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "src/lib.rs:10:11: DOC002 errors-doc: `load` forwards errors from `read`, but `# \
             Errors` does not list it; add \"* Forwards [`read`]'s return values on failure.\""
        ]
    );
}

#[test]
fn diff_that_inserts_a_misplaced_item_reports_the_item_it_displaces() {
    let directory =
        test_directory("diff_that_inserts_a_misplaced_item_reports_the_item_it_displaces");
    write_file(
        &directory,
        "src/lib.rs",
        "pub fn a() {}\nfn b() {}\npub fn c() {}\nmod m {\n    fn d() {}\n    pub fn e() {}\n}\n",
    );
    let diff_text = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,0 +2 @@
+fn b() {}
";
    let output = run(
        &directory,
        &["--rule", "symbol-order", "--diff", "-"],
        diff_text,
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "src/lib.rs:3:1: ORG001 symbol-order: pub fn `c` should come after pub fn `a`: pub \
             items come before private items"
        ]
    );
}

#[test]
fn empty_diff_checks_nothing_and_exits_zero() {
    let directory = test_directory("empty_diff_checks_nothing_and_exits_zero");
    write_file(&directory, "a.rs", INVALID_SUPPRESSION);
    let output = run(&directory, &["--diff", "-"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn github_format_renders_workflow_commands() {
    let directory = test_directory("github_format_renders_workflow_commands");
    write_file(
        &directory,
        "a.rs",
        "// yscope-linter: allow(nope): reason\n",
    );
    let output = run(&directory, &["--format", "github", "a.rs"], "");
    assert_eq!(
        stdout_lines(&output),
        [
            "::error file=a.rs,line=1,col=1,title=LNT002 invalid-suppression::unknown rule \
             `nope`; expected a rule name or code, one of comment-greedy-wrap (DOC001), \
             errors-doc (DOC002), returns-doc (DOC005), symbol-order (ORG001), trait-params-doc \
             (DOC004), type-params-doc (DOC003), or a set, one of DOC, ORG"
        ]
    );
}

#[test]
fn fatal_errors_exit_two_with_empty_stdout() {
    let directory = test_directory("fatal_errors_exit_two_with_empty_stdout");
    write_file(&directory, "a.rs", INVALID_SUPPRESSION);
    write_file(&directory, "dir/b.rs", "");
    let cases: [&[&str]; 7] = [
        &[],
        &["a.rs", "missing.rs"],
        &["a.rs:0"],
        &["dir:1-2"],
        &["--rule", "unknown", "a.rs"],
        &["--rule", "doc001", "a.rs"],
        &["--rule", "LNT002", "a.rs"],
    ];
    for args in cases {
        let output = run(&directory, args, "");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(stdout_lines(&output), Vec::<String>::new(), "{args:?}");
    }
    for diff_text in [
        "+++ \"b/a b.rs\"\n",
        "+++ b/a.rs\n@@ -1 +0 @@\n",
        "+++ b/a.rs\n@@ -1 +18446744073709551615,2 @@\n",
    ] {
        let output = run(&directory, &["--diff", "-"], diff_text);
        assert_eq!(output.status.code(), Some(2), "{diff_text:?}");
        assert_eq!(stdout_lines(&output), Vec::<String>::new(), "{diff_text:?}");
    }
}

#[test]
fn version_flag_prints_the_package_version() {
    let directory = test_directory("version_flag_prints_the_package_version");
    let output = run(&directory, &["--version"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout_lines(&output),
        [format!("yscope-linter {}", env!("CARGO_PKG_VERSION"))]
    );
}

#[test]
fn param_doc_rules_honor_rule_selection_and_suppressions() {
    let directory = test_directory("param_doc_rules_honor_rule_selection_and_suppressions");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "/// A cache.\n",
            "struct Cache<Value>(Value);\n",
            "\n",
            "trait Store {\n",
            "    /// Loads.\n",
            "    fn load(&self, key: &str);\n",
            "\n",
            "    // yscope-linter: allow(trait-params-doc): reason\n",
            "    /// Saves.\n",
            "    fn save(&self, key: &str);\n",
            "}\n",
            "\n",
            "// yscope-linter: allow-item(type-params-doc): reason\n",
            "/// A map.\n",
            "type Map<Key> = Vec<Key>;\n",
        ),
    );
    let type_params_finding = "a.rs:1:1: DOC003 type-params-doc: struct `Cache` has generic \
                               parameters but no `# Type Parameters` section; add one with a \
                               bullet for each of `Value`";
    let trait_params_finding = "a.rs:5:5: DOC004 trait-params-doc: trait method `load` has \
                                parameters but no `# Parameters` section; add one with a bullet \
                                for each of `key`";
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [type_params_finding, trait_params_finding]
    );
    assert_eq!(
        stdout_lines(&run(&directory, &["--rule", "type-params-doc", "a.rs"], "")),
        [type_params_finding]
    );
    assert_eq!(
        stdout_lines(&run(
            &directory,
            &["--rule", "trait-params-doc", "a.rs"],
            ""
        )),
        [trait_params_finding]
    );
}

#[test]
fn diff_that_adds_a_generic_parameter_reports_the_missing_bullet() {
    let directory = test_directory("diff_that_adds_a_generic_parameter_reports_the_missing_bullet");
    write_file(
        &directory,
        "src/lib.rs",
        "/// Loads.\n///\n/// # Type Parameters\n///\n/// * `Value` - The value.\npub fn \
         load<Value, Codec>() {}\n\n/// Saves.\npub fn save<Value>() {}\n",
    );
    let diff_text = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -6 +6 @@
-pub fn load<Value>() {}
+pub fn load<Value, Codec>() {}
";
    let output = run(&directory, &["--diff", "-"], diff_text);
    assert_eq!(
        stdout_lines(&output),
        [
            "src/lib.rs:3:1: DOC003 type-params-doc: `# Type Parameters` doesn't document \
             `Codec`; add \"* `Codec` - ...\""
        ]
    );
}

#[test]
fn documented_fn_returning_a_result_needs_returns_and_errors_sections() {
    let directory =
        test_directory("documented_fn_returning_a_result_needs_returns_and_errors_sections");
    let source_text = concat!(
        "/// Decodes output payloads from a successful result with no child submissions.\n",
        "fn decode_output_payloads(bytes: Vec<u8>) -> anyhow::Result<Vec<Vec<u8>>> {\n",
        "    let outcome = ExecutionSuccessOutcome::from_wire(bytes)?;\n",
        "    Ok(TaskOutputsSerializer::deserialize(&outcome.outputs)?)\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            "a.rs:1:1: DOC002 errors-doc: fn `decode_output_payloads` returns a `Result` but its \
             docstring has no `# Errors` section; add one",
            "a.rs:1:1: DOC005 returns-doc: fn `decode_output_payloads` returns a value but its \
             docstring has no `# Returns` section; add one",
        ]
    );
}

#[test]
fn imported_struct_named_like_a_result_is_a_value_whatever_files_are_checked() {
    let directory =
        test_directory("imported_struct_named_like_a_result_is_a_value_whatever_files_are_checked");
    write_file(&directory, "Cargo.toml", "");
    write_file(
        &directory,
        "tests/infra.rs",
        "pub struct WorkloadResult;\npub type DbResult<T> = Result<T, DbError>;\n",
    );
    write_file(
        &directory,
        "tests/workload.rs",
        concat!(
            "use super::infra::DbResult;\n",
            "use super::infra::WorkloadResult;\n",
            "\n",
            "/// Runs.\n",
            "///\n",
            "/// # Returns\n",
            "///\n",
            "/// The workload's result.\n",
            "fn run() -> WorkloadResult {\n",
            "    WorkloadResult\n",
            "}\n",
            "\n",
            "/// Loads.\n",
            "///\n",
            "/// # Returns\n",
            "///\n",
            "/// The loaded value on success.\n",
            "fn load() -> DbResult<u8> {\n",
            "    Ok(1)\n",
            "}\n",
        ),
    );
    for target in ["tests", "tests/workload.rs"] {
        assert_eq!(
            stdout_lines(&run(&directory, &[target], "")),
            [
                "tests/workload.rs:13:1: DOC002 errors-doc: fn `load` returns a `Result` but its \
                 docstring has no `# Errors` section; add one"
            ],
            "{target}"
        );
    }
}

#[test]
fn missing_section_findings_honor_rule_selection_and_suppressions() {
    let directory =
        test_directory("missing_section_findings_honor_rule_selection_and_suppressions");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "// yscope-linter: allow-item(DOC005): reason\n",
            "/// Loads.\n",
            "fn load() -> u8 {\n",
            "    1\n",
            "}\n",
            "\n",
            "// yscope-linter: allow(returns-doc): reason\n",
            "/// Saves.\n",
            "fn save() -> u8 {\n",
            "    1\n",
            "}\n",
            "\n",
            "// yscope-linter: allow-item(errors-doc): reason\n",
            "/// Opens.\n",
            "fn open() -> Result<(), E> {\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Counts.\n",
            "fn count() -> Result<usize, E> {\n",
            "    Ok(1)\n",
            "}\n",
        ),
    );
    let errors_doc_finding = "a.rs:19:1: DOC002 errors-doc: fn `count` returns a `Result` but its \
                              docstring has no `# Errors` section; add one";
    let returns_doc_finding = "a.rs:19:1: DOC005 returns-doc: fn `count` returns a value but its \
                               docstring has no `# Returns` section; add one";
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [errors_doc_finding, returns_doc_finding]
    );
    for rule in ["returns-doc", "DOC005"] {
        assert_eq!(
            stdout_lines(&run(&directory, &["--rule", rule, "a.rs"], "")),
            [returns_doc_finding],
            "{rule}"
        );
    }
    assert_eq!(
        stdout_lines(&run(&directory, &["--rule", "errors-doc", "a.rs"], "")),
        [errors_doc_finding]
    );
}

#[test]
fn rule_flag_and_suppressions_accept_codes_and_sets() {
    let directory = test_directory("rule_flag_and_suppressions_accept_codes_and_sets");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "// yscope-linter: allow(DOC003): reason\n",
            "/// A cache.\n",
            "pub struct Cache<Value>(Value);\n",
            "// yscope-linter: allow-item(DOC): reason\n",
            "/// A map.\n",
            "pub type Map<Key> = Vec<Key>;\n",
            "fn a() {}\n",
            "pub fn b() {}\n",
        ),
    );
    let symbol_order_finding = "a.rs:8:1: ORG001 symbol-order: pub fn `b` should come after pub \
                                type `Map`: pub items come before private items";
    for rule in ["ORG", "ORG001", "symbol-order"] {
        assert_eq!(
            stdout_lines(&run(&directory, &["--rule", rule, "a.rs"], "")),
            [symbol_order_finding],
            "{rule}"
        );
    }
    assert_eq!(
        stdout_lines(&run(&directory, &["--rule", "DOC", "a.rs"], "")),
        Vec::<String>::new()
    );

    let unsuppressed = fs::read_to_string(directory.join("a.rs"))
        .expect("failed to read the test file")
        .lines()
        .filter(|line| !line.contains("yscope-linter:"))
        .collect::<Vec<_>>()
        .join("\n");
    write_file(&directory, "b.rs", &unsuppressed);
    let codes_and_names: Vec<_> = stdout_lines(&run(&directory, &["--rule", "DOC", "b.rs"], ""))
        .into_iter()
        .map(|line| {
            line.split(": ")
                .nth(1)
                .expect("a diagnostic has a code")
                .to_owned()
        })
        .collect();
    assert_eq!(
        codes_and_names,
        ["DOC003 type-params-doc", "DOC003 type-params-doc"]
    );
}
