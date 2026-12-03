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

/// A fn with an opaque site at its own depth on line 11 and one in a closure on line 13: the
/// example of y-scope/yscope-linter#15.
const OPAQUE_SITES: &str = concat!(
    "/// Streams the messages.\n",
    "///\n",
    "/// # Errors\n",
    "///\n",
    "/// ## Forwarded from calls\n",
    "///\n",
    "/// * [`Store::open`]'s errors.\n",
    "fn messages(store: &Store) -> Result<impl Iterator<Item = Result<String, Error>>, Error> {\n",
    "    let cursor = store.open()?;\n",
    "    let pending = store.pending;\n",
    "    pending?;\n",
    "    Ok(cursor.map(|res| {\n",
    "        let doc = res?;\n",
    "        Ok(doc.message)\n",
    "    }))\n",
    "}\n",
);

/// [`OPAQUE_SITES`] with a `## Forwarded from values` subsection, which shifts the sites to lines
/// 15 and 17.
const OPAQUE_SITES_WITH_VALUES: &str = concat!(
    "/// Streams the messages.\n",
    "///\n",
    "/// # Errors\n",
    "///\n",
    "/// ## Forwarded from calls\n",
    "///\n",
    "/// * [`Store::open`]'s errors.\n",
    "///\n",
    "/// ## Forwarded from values\n",
    "///\n",
    "/// * The store's pending error, as [`Error::Pending`].\n",
    "fn messages(store: &Store) -> Result<impl Iterator<Item = Result<String, Error>>, Error> {\n",
    "    let cursor = store.open()?;\n",
    "    let pending = store.pending;\n",
    "    pending?;\n",
    "    Ok(cursor.map(|res| {\n",
    "        let doc = res?;\n",
    "        Ok(doc.message)\n",
    "    }))\n",
    "}\n",
);

/// The confirmation of the opaque site on the `pending?;` line of [`OPAQUE_SITES`].
const PENDING_CONFIRMED: &str =
    "    pending?; // yscope-linter: allow(errors-doc-opaque): the pending error\n";

/// The DOC005 findings of [`OPAQUE_SITES`] in `a.rs`.
const OPAQUE_SITE_FINDINGS: [&str; 2] = [
    "a.rs:11:12: DOC005 errors-doc-opaque: `pending?` forwards `pending`, bound from \
     `store.pending`, which `errors-doc` can't attribute; confirm that `# Errors` documents its \
     errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name \
     its source, such as with `.map_err(..)`",
    "a.rs:13:22: DOC005 errors-doc-opaque: `res?` forwards an item of `cursor`, bound from \
     `store.open()`, in a closure, which `errors-doc` can't attribute; confirm that its errors \
     are documented where they go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on \
     its statement, or name its source, such as with `.map_err(..)`",
];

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

/// Runs the binary in `directory` with `args`.
///
/// # Returns
///
/// The positions of the `invalid-suppression` findings, each as `file:line:column`.
///
/// # Panics
///
/// Panics if a finding has no position.
fn invalid_suppression_positions(directory: &Path, args: &[&str]) -> Vec<String> {
    stdout_lines(&run(directory, args, ""))
        .iter()
        .filter(|line| line.contains("LNT002"))
        .map(|line| {
            line.split(": ")
                .next()
                .expect("a diagnostic has a position")
                .to_owned()
        })
        .collect()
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
        "a.rs:7:1: DOC002 errors-doc: \"[`load`]'s errors\" names a function whose errors \
         `checks` never forwards",
    ];
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(stdout_lines(&output), expected_lines);

    let output = run(&directory, &["--skip-tests", "a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn returns_an_error_if_sections_get_only_generic_findings() {
    let directory = test_directory("returns_an_error_if_sections_get_only_generic_findings");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// Returns an error if:\n",
            "///\n",
            "/// * [`Error::Missing`] if the file is missing.\n",
            "/// * Forwards [`open`]'s return values on failure.\n",
            "fn load() -> Result<(), Error> {\n",
            "    open()?;\n",
            "    read()?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Saves.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`open`]'s errors.\n",
            "fn save() -> Result<(), Error> {\n",
            "    open()?;\n",
            "    write()?;\n",
            "    Ok(())\n",
            "}\n",
            "\n",
            "/// Copies.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// * Forwards [`open`]'s return values on failure.\n",
            "fn copy() -> Result<(), Error> {\n",
            "    // yscope-linter: allow(errors-doc): the callee is internal.\n",
            "    read()?;\n",
            "    open()\n",
            "}\n",
        ),
    );
    let output = run(&directory, &["--rule", "errors-doc", "a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:5:1: DOC002 errors-doc: `load` can fail, but its `# Errors` section has no \
             subsection; document its errors under `## Returned directly` and `## Forwarded from \
             calls`",
            "a.rs:7:1: DOC002 errors-doc: this bullet is outside the subsections and documents \
             nothing; move it to `## Returned directly` or `## Forwarded from calls`",
            "a.rs:8:1: DOC002 errors-doc: this bullet is outside the subsections and documents \
             nothing; move it to `## Returned directly` or `## Forwarded from calls`",
            "a.rs:10:11: DOC002 errors-doc: `load` forwards errors from `open`, but `Forwarded \
             from calls` has no bullet for it; add \"* [`open`]'s errors.\"",
            "a.rs:11:11: DOC002 errors-doc: `load` forwards errors from `read`, but `Forwarded \
             from calls` has no bullet for it; add \"* [`read`]'s errors.\"",
            "a.rs:24:12: DOC002 errors-doc: `save` forwards errors from `write`, but `Forwarded \
             from calls` has no bullet for it; add \"* [`write`]'s errors.\"",
            "a.rs:32:1: DOC002 errors-doc: `copy` can fail, but its `# Errors` section has no \
             subsection; document its errors under `## Returned directly` and `## Forwarded from \
             calls`",
            "a.rs:32:1: DOC002 errors-doc: this bullet is outside the subsections and documents \
             nothing; move it to `## Returned directly` or `## Forwarded from calls`",
            "a.rs:36:5: DOC002 errors-doc: `copy` forwards errors from `open`, but `Forwarded \
             from calls` has no bullet for it; add \"* [`open`]'s errors.\"",
        ]
    );
}

#[test]
fn skip_tests_list_skips_test_code_in_the_listed_rules_only() {
    let directory = test_directory("skip_tests_list_skips_test_code_in_the_listed_rules_only");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    /// A wrapper.\n",
            "    pub struct Wrapper<T>(T);\n",
            "    fn a() {}\n",
            "    pub fn b() {}\n",
            "}\n",
        ),
    );
    let type_params_doc_finding = "a.rs:3:5: DOC003 type-params-doc: struct `Wrapper` has generic \
                                   parameters but no `# Type Parameters` section; add one with a \
                                   bullet for each of `T`";
    let symbol_order_finding = "a.rs:6:5: ORG001 symbol-order: pub fn `b` should come after pub \
                                struct `Wrapper`: pub items come before private items";
    let cases: [(&[&str], &[&str]); 4] = [
        (&[], &[type_params_doc_finding, symbol_order_finding]),
        (&["--skip-tests=ORG001"], &[type_params_doc_finding]),
        (&["--skip-tests=DOC"], &[symbol_order_finding]),
        (&["--skip-tests=type-params-doc,ORG001"], &[]),
    ];
    for (flags, expected_lines) in cases {
        let args: Vec<&str> = flags.iter().copied().chain(["a.rs"]).collect();
        assert_eq!(
            stdout_lines(&run(&directory, &args, "")),
            expected_lines,
            "{flags:?}"
        );
    }
}

#[test]
fn skip_tests_list_warns_about_naming_a_rule_without_a_test_code_mode() {
    let directory =
        test_directory("skip_tests_list_warns_about_naming_a_rule_without_a_test_code_mode");
    write_file(
        &directory,
        "a.rs",
        "#[cfg(test)]\nmod tests {\n    // aaaa\n    // bbb\n}\n",
    );
    let summary = "yscope-linter: 1 diagnostic in 1 file checked, 0 generated files skipped\n";
    let warning = "yscope-linter: warning: `comment-greedy-wrap` (DOC001) has no notion of test \
                   code, so naming it has no effect; remove it from `--skip-tests`\n";
    let expected_lines = stdout_lines(&run(&directory, &["a.rs"], ""));
    assert_ne!(expected_lines, Vec::<String>::new());
    let cases: [(&str, String); 2] = [
        (
            "--skip-tests=DOC001,comment-greedy-wrap",
            format!("{warning}{summary}"),
        ),
        ("--skip-tests=DOC", summary.to_owned()),
    ];
    for (flag, expected_stderr) in cases {
        let output = run(&directory, &[flag, "a.rs"], "");
        assert_eq!(stdout_lines(&output), expected_lines, "{flag}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected_stderr,
            "{flag}"
        );
    }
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
            "/// Pairs.\n",
            "///\n",
            "/// # Returns\n",
            "///\n",
            "/// The pair.\n",
            "fn pair() -> (u8, u8) {\n",
            "    (0, 0)\n",
            "}\n",
            "pub fn b() {}\n",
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
            "src/tests.rs:12:1: DOC006 tuple-returns-doc: `pair` returns a tuple; start `# \
             Returns` with \"A tuple containing:\"",
            "src/tests.rs:16:1: ORG001 symbol-order: pub fn `b` should come after pub trait \
             `Store`: pub items come before private items",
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
            "{problem} errors-doc, errors-doc-opaque, symbol-order, trait-params-doc, \
             tuple-returns-doc, type-params-doc check it as non-test code"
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
        stdout_lines(&run(
            &directory,
            &["--skip-tests=type-params-doc,ORG001", "dir/child.rs"],
            ""
        )),
        [format!(
            "{problem} symbol-order, type-params-doc check it as non-test code"
        )]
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
fn diff_that_deletes_a_call_bullet_reports_the_missing_call() {
    let directory = test_directory("diff_that_deletes_a_call_bullet_reports_the_missing_call");
    write_file(
        &directory,
        "src/lib.rs",
        "/// Loads.\n///\n/// # Errors\n///\n/// ## Forwarded from calls\n///\n/// * [`open`]'s \
         errors.\npub fn load() -> Result<(), E> {\n    open()?;\n    read()?;\n    Ok(())\n}\n",
    );
    let diff_text = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -8 +7,0 @@
-/// * [`read`]'s errors.
";
    let output = run(&directory, &["--diff", "-"], diff_text);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "src/lib.rs:10:11: DOC002 errors-doc: `load` forwards errors from `read`, but \
             `Forwarded from calls` has no bullet for it; add \"* [`read`]'s errors.\""
        ]
    );
}

#[test]
fn diff_that_changes_a_line_of_a_fn_reports_every_opaque_site_of_the_fn() {
    let directory =
        test_directory("diff_that_changes_a_line_of_a_fn_reports_every_opaque_site_of_the_fn");
    write_file(
        &directory,
        "a.rs",
        &format!("{OPAQUE_SITES}\nfn other() {{}}\n"),
    );
    let diff_text = "\
--- a/a.rs
+++ b/a.rs
@@ -1 +1 @@
-/// Streams messages.
+/// Streams the messages.
";
    let output = run(
        &directory,
        &["--rule", "errors-doc-opaque", "--diff", "-"],
        diff_text,
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout_lines(&output), OPAQUE_SITE_FINDINGS);
    let outside_diff_text = "\
--- a/a.rs
+++ b/a.rs
@@ -18 +18 @@
-fn other() { }
+fn other() {}
";
    let output = run(
        &directory,
        &["--rule", "errors-doc-opaque", "--diff", "-"],
        outside_diff_text,
    );
    assert_eq!(output.status.code(), Some(0));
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
             errors-doc (DOC002), errors-doc-opaque (DOC005), symbol-order (ORG001), \
             trait-params-doc (DOC004), tuple-returns-doc (DOC006), type-params-doc (DOC003), or \
             a set, one of DOC, ORG"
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
fn tuple_returns_doc_honors_rule_selection_and_suppressions() {
    let directory = test_directory("tuple_returns_doc_honors_rule_selection_and_suppressions");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "/// Splits.\n",
            "///\n",
            "/// # Returns\n",
            "///\n",
            "/// The parts.\n",
            "fn split() -> (u8, u8) {\n",
            "    (0, 0)\n",
            "}\n",
            "\n",
            "// yscope-linter: allow(DOC006): reason\n",
            "/// Joins.\n",
            "///\n",
            "/// # Returns\n",
            "///\n",
            "/// The parts.\n",
            "fn join() -> (u8, u8) {\n",
            "    (0, 0)\n",
            "}\n",
            "\n",
            "// yscope-linter: allow-item(tuple-returns-doc): reason\n",
            "/// Pairs.\n",
            "///\n",
            "/// # Returns\n",
            "///\n",
            "/// The parts.\n",
            "fn pair() -> (u8, u8) {\n",
            "    (0, 0)\n",
            "}\n",
        ),
    );
    let finding = "a.rs:5:1: DOC006 tuple-returns-doc: `split` returns a tuple; start `# Returns` \
                   with \"A tuple containing:\"";
    for args in [
        &["a.rs"][..],
        &["--rule", "tuple-returns-doc", "a.rs"],
        &["--rule", "DOC006", "a.rs"],
        &["--rule", "DOC", "a.rs"],
    ] {
        assert_eq!(
            stdout_lines(&run(&directory, args, "")),
            [finding],
            "{args:?}"
        );
    }
    assert_eq!(
        stdout_lines(&run(&directory, &["--rule", "DOC003", "a.rs"], "")),
        Vec::<String>::new()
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
        [
            "a.rs:4:1: LNT002 invalid-suppression: the set `DOC` doesn't name `errors-doc-opaque` \
             (DOC005), whose sites are confirmed one statement at a time, which `allow-item` \
             can't do; name the set's other rules instead (`DOC001`, `DOC002`, `DOC003`, \
             `DOC004`, `DOC006`), and for each site, put `// yscope-linter: \
             allow(errors-doc-opaque): <reason>` on its own line above the statement, or at the \
             end of the line of the site"
        ]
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

#[test]
fn width_flag_decides_where_a_suppression_reason_ends() {
    let directory = test_directory("width_flag_decides_where_a_suppression_reason_ends");
    write_file(
        &directory,
        "a.rs",
        concat!(
            "/// Runs the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`Store::insert`]'s errors.\n",
            "fn run(&self, job: Job) -> Result<(), Error> {\n",
            "    self.store.insert(&job)?;\n",
            "    // yscope-linter: allow(errors-doc): the audit log documents its own errors, and \
             the caller\n",
            "    // reports them to the user\n",
            "    self.audit\n",
            "        .record(&job)\n",
            "        .await?;\n",
            "    Ok(())\n",
            "}\n",
        ),
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    let output = run(&directory, &["--width", "120", "a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:10:5: LNT003 unused-suppression: this suppression of errors-doc covers no \
             finding on line 11; remove it",
            "a.rs:14:15: DOC002 errors-doc: `run` forwards errors from `record`, but `Forwarded \
             from calls` has no bullet for it; add \"* [`<type>::record`]'s errors.\", with the \
             method's type or trait in place of `<type>`"
        ]
    );
}

#[test]
fn errors_doc_opaque_reports_unconfirmed_sites() {
    let directory = test_directory("errors_doc_opaque_reports_unconfirmed_sites");
    write_file(&directory, "a.rs", OPAQUE_SITES);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout_lines(&output), OPAQUE_SITE_FINDINGS);
}

#[test]
fn errors_doc_opaque_sites_are_confirmed_one_statement_at_a_time() {
    let directory = test_directory("errors_doc_opaque_sites_are_confirmed_one_statement_at_a_time");
    let confirmed = OPAQUE_SITES_WITH_VALUES
        .replace("    pending?;\n", PENDING_CONFIRMED)
        .replace(
            "        let doc = res?;\n",
            "        // yscope-linter: allow(errors-doc-opaque): becomes `Error::Mongo`\n        \
             let doc = res?;\n",
        );
    write_file(&directory, "a.rs", &confirmed);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    let double = confirmed.replace("let doc = res?;", "let doc = res??;");
    write_file(&directory, "a.rs", &double);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        Vec::<String>::new()
    );

    let whole_statement = OPAQUE_SITES_WITH_VALUES
        .replace(
            "    pending?;\n",
            "    // yscope-linter: allow(errors-doc-opaque): the pending error\n    pending?;\n",
        )
        .replace(
            "    Ok(cursor.map(",
            "    // yscope-linter: allow(errors-doc-opaque): the items' errors\n    Ok(cursor.map(",
        );
    write_file(&directory, "a.rs", &whole_statement);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn errors_doc_opaque_confirmations_are_independent_of_errors_doc() {
    let directory = test_directory("errors_doc_opaque_confirmations_are_independent_of_errors_doc");
    let errors_doc_allow = OPAQUE_SITES
        .replace(
            "    pending?;\n",
            "    pending?; // yscope-linter: allow(errors-doc): the pending error\n",
        )
        .replace(
            "        let doc = res?;\n",
            "        let doc = res?; // yscope-linter: allow(errors-doc-opaque): the items' \
             errors\n",
        );
    write_file(&directory, "a.rs", &errors_doc_allow);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            OPAQUE_SITE_FINDINGS[0],
            "a.rs:11:15: LNT003 unused-suppression: this suppression of errors-doc covers no \
             finding on line 11; remove it",
        ]
    );

    let missing_forward = errors_doc_allow
        .replace(
            "    pending?; // yscope-linter: allow(errors-doc): the pending error\n",
            "    // yscope-linter: allow(errors-doc-opaque): the pending error\n    pending?;\n",
        )
        .replace(
            "    let cursor = store.open()?;\n",
            "    // yscope-linter: allow(errors-doc-opaque): no site here\n    let cursor = \
             store.load()?;\n",
        );
    write_file(&directory, "a.rs", &missing_forward);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            "a.rs:3:1: DOC005 errors-doc-opaque: `messages` forwards errors from values at 1 \
             confirmed opaque site on line 13, but `# Errors` has no `## Forwarded from values` \
             subsection; add it as the last subsection, and describe those errors in it",
            "a.rs:7:1: DOC002 errors-doc: \"[`Store::open`]'s errors\" names a function whose \
             errors `messages` never forwards from a call; remove the bullet, or, if a value that \
             `messages` forwards carries them, move the bullet under `Forwarded from values`",
            "a.rs:9:5: LNT003 unused-suppression: this suppression of errors-doc-opaque covers no \
             finding on line 10; remove it",
            "a.rs:10:30: DOC002 errors-doc: `messages` forwards errors from `load`, but \
             `Forwarded from calls` has no bullet for it; add \"* [`<type>::load`]'s errors.\", \
             with the method's type or trait in place of `<type>`",
        ]
    );
}

#[test]
fn rewritten_sites_leave_unused_confirmations() {
    let directory = test_directory("rewritten_sites_leave_unused_confirmations");
    let confirmed = OPAQUE_SITES_WITH_VALUES
        .replace("    pending?;\n", PENDING_CONFIRMED)
        .replace(
            "        let doc = res?;\n",
            "        // yscope-linter: allow(errors-doc-opaque): becomes `Error::Mongo`\n        \
             let doc = res?;\n",
        );
    write_file(&directory, "a.rs", &confirmed);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        Vec::<String>::new()
    );

    let rewritten = confirmed.replace("let doc = res?;", "let doc = res.map_err(Error::Mongo)?;");
    write_file(&directory, "a.rs", &rewritten);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            "a.rs:17:9: LNT003 unused-suppression: this suppression of errors-doc-opaque covers \
             no finding on line 18; remove it",
        ]
    );

    let removed = confirmed
        .replace(
            "///\n/// ## Forwarded from values\n///\n/// * The store's pending error, as \
             [`Error::Pending`].\n",
            "",
        )
        .replace(
            PENDING_CONFIRMED,
            "    drop(pending); // yscope-linter: allow(errors-doc-opaque): the pending error\n",
        );
    write_file(&directory, "a.rs", &removed);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            "a.rs:11:20: LNT003 unused-suppression: this suppression of errors-doc-opaque covers \
             no finding on line 11; remove it",
        ]
    );
}

#[test]
fn forwarded_from_values_follows_confirmed_sites() {
    let directory = test_directory("forwarded_from_values_follows_confirmed_sites");
    write_file(
        &directory,
        "a.rs",
        &OPAQUE_SITES.replace("    pending?;\n", PENDING_CONFIRMED),
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:3:1: DOC005 errors-doc-opaque: `messages` forwards errors from values at 1 \
             confirmed opaque site on line 11, but `# Errors` has no `## Forwarded from values` \
             subsection; add it as the last subsection, and describe those errors in it",
            OPAQUE_SITE_FINDINGS[1],
        ]
    );

    let documented = OPAQUE_SITES_WITH_VALUES
        .replace("    pending?;\n", PENDING_CONFIRMED)
        .replace(
            "        let doc = res?;\n",
            "        let doc = res?; // yscope-linter: allow(errors-doc-opaque): the items' \
             errors\n",
        );
    write_file(&directory, "a.rs", &documented);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    let unconfirmed = documented.replace(PENDING_CONFIRMED, "    pending?;\n");
    write_file(&directory, "a.rs", &unconfirmed);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:9:1: DOC005 errors-doc-opaque: `messages` has `## Forwarded from values`, but \
             its opaque site at its own depth isn't confirmed; confirm the site with `// \
             yscope-linter: allow(errors-doc-opaque): <reason>` on its statement if the \
             subsection documents its errors, or remove the subsection (its confirmed opaque site \
             on line 17 is in a closure or block that `messages` doesn't run directly, whose \
             errors are documented where its value goes)",
            "a.rs:15:12: DOC005 errors-doc-opaque: `pending?` forwards `pending`, bound from \
             `store.pending`, which `errors-doc` can't attribute; confirm that `# Errors` \
             documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` on \
             its statement, or name its source, such as with `.map_err(..)`",
        ]
    );
}

#[test]
fn diff_that_changes_a_line_of_a_fn_reports_its_missing_forwarded_from_values() {
    let directory = test_directory(
        "diff_that_changes_a_line_of_a_fn_reports_its_missing_forwarded_from_values",
    );
    write_file(
        &directory,
        "a.rs",
        &OPAQUE_SITES.replace("    pending?;\n", PENDING_CONFIRMED),
    );
    let diff_text = "\
--- a/a.rs
+++ b/a.rs
@@ -14 +14 @@
-        Ok(doc.text)
+        Ok(doc.message)
";
    let output = run(
        &directory,
        &["--rule", "errors-doc-opaque", "--diff", "-"],
        diff_text,
    );
    assert_eq!(output.status.code(), Some(1));
    let positions: Vec<String> = stdout_lines(&output)
        .iter()
        .map(|line| {
            line.split(": ")
                .next()
                .expect("a diagnostic has a position")
                .to_owned()
        })
        .collect();
    assert_eq!(positions, ["a.rs:3:1", "a.rs:13:22"]);
}

#[test]
fn opaque_sites_keep_no_errors_doc_bullets() {
    let directory = test_directory("opaque_sites_keep_no_errors_doc_bullets");
    let finish = concat!(
        "/// Finishes the archive.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Returned directly\n",
        "///\n",
        "/// * [`tokio::task::JoinError`] if the indexing task panics.\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`run_indexer`]'s errors.\n",
        "async fn finish(indexer: JoinHandle<Result<(), Error>>) -> Result<(), Error> {\n",
        "    indexer.await??; // yscope-linter: allow(errors-doc-opaque): the indexer's errors\n",
        "    Ok(())\n",
        "}\n",
        "async fn run_indexer() -> Result<(), Error> {\n",
        "    Ok(())\n",
        "}\n",
    );
    write_file(&directory, "a.rs", finish);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:3:1: DOC005 errors-doc-opaque: `finish` forwards errors from values at 2 \
             confirmed opaque sites on line 13, but `# Errors` has no `## Forwarded from values` \
             subsection; add it as the last subsection, and describe those errors in it",
            "a.rs:7:1: DOC002 errors-doc: [`tokio::task::JoinError`] is documented under \
             `Returned directly`, but `finish` never returns it directly; remove the bullet, \
             document the call that returns it under `Forwarded from calls`, or, if a value that \
             `finish` forwards carries it, move the bullet under `Forwarded from values`",
            "a.rs:11:1: DOC002 errors-doc: \"[`run_indexer`]'s errors\" names a function whose \
             errors `finish` never forwards from a call; remove the bullet, or, if a value that \
             `finish` forwards carries them, move the bullet under `Forwarded from values`",
        ]
    );

    let moved = finish.replace(
        "/// ## Returned directly\n///\n/// * [`tokio::task::JoinError`] if the indexing task \
         panics.\n///\n/// ## Forwarded from calls\n///\n/// * [`run_indexer`]'s errors.\n",
        "/// ## Forwarded from values\n///\n/// * The indexing task's join error, as \
         [`tokio::task::JoinError`].\n/// * The indexing task's errors, from [`run_indexer`].\n",
    );
    write_file(&directory, "a.rs", &moved);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn errors_doc_opaque_rejects_broad_suppressions() {
    let directory = test_directory("errors_doc_opaque_rejects_broad_suppressions");
    let placement = "put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line \
                     above the statement, or at the end of the line of the site";
    let broad = format!(
        "// yscope-linter: allow-file(errors-doc-opaque): reason\n{}",
        OPAQUE_SITES
            .replace(
                "/// Streams the messages.\n",
                "// yscope-linter: allow(errors-doc-opaque): reason\n/// Streams the messages.\n",
            )
            .replace(
                "    pending?;\n",
                "    // yscope-linter: allow-start(errors-doc-opaque): reason\n    pending?;\n    \
                 // yscope-linter: allow-end(errors-doc-opaque)\n",
            )
            .replace(
                "        let doc = res?;\n",
                "        // yscope-linter: allow(DOC): reason\n        let doc = res?;\n",
            )
    );
    write_file(&directory, "a.rs", &broad);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            format!(
                "a.rs:1:1: LNT002 invalid-suppression: `allow-file` can't confirm \
                 `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; \
                 {placement}"
            ),
            format!(
                "a.rs:2:1: LNT002 invalid-suppression: an `allow` in a fn's header can't confirm \
                 `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; \
                 {placement}, splitting a one-line fn first"
            ),
            format!(
                "a.rs:13:5: LNT002 invalid-suppression: `allow-start` can't confirm \
                 `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; \
                 {placement}"
            ),
            OPAQUE_SITE_FINDINGS[0].replace("a.rs:11:12", "a.rs:14:12"),
            format!(
                "a.rs:15:5: LNT002 invalid-suppression: `allow-end` can't confirm \
                 `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; \
                 {placement}"
            ),
            "a.rs:17:9: LNT002 invalid-suppression: the set `DOC` doesn't name \
             `errors-doc-opaque` (DOC005), whose sites are confirmed one statement at a time; \
             name it by its name or code"
                .to_owned(),
            "a.rs:17:9: LNT003 unused-suppression: this suppression of comment-greedy-wrap, \
             errors-doc, trait-params-doc, tuple-returns-doc, type-params-doc covers no finding \
             on line 18; remove it"
                .to_owned(),
            OPAQUE_SITE_FINDINGS[1].replace("a.rs:13:22", "a.rs:18:22"),
        ]
    );
    let output = run(&directory, &["--rule", "ORG", "a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    write_file(
        &directory,
        "b.rs",
        concat!(
            "/// Loads.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`gone`]'s errors.\n",
            "fn load() -> Result<(), Error> { // yscope-linter: allow(DOC): the doc is generated\n",
            "    Ok(())\n",
            "}\n",
        ),
    );
    assert_eq!(
        stdout_lines(&run(&directory, &["b.rs"], "")),
        [format!(
            "b.rs:8:34: LNT002 invalid-suppression: the set `DOC` doesn't name \
             `errors-doc-opaque` (DOC005), whose sites are confirmed one statement at a time, \
             which an `allow` in a fn's header can't do; name the set's other rules instead \
             (`DOC001`, `DOC002`, `DOC003`, `DOC004`, `DOC006`), and for each site, {placement}"
        )]
    );
    let advised = fs::read_to_string(directory.join("b.rs"))
        .expect("failed to read the test file")
        .replace(
            "allow(DOC)",
            "allow(DOC001, DOC002, DOC003, DOC004, DOC006)",
        );
    write_file(&directory, "b.rs", &advised);
    assert_eq!(
        stdout_lines(&run(&directory, &["b.rs"], "")),
        Vec::<String>::new()
    );
}

#[test]
fn broad_forms_naming_errors_doc_opaque_above_test_items_are_rejected_with_skip_tests() {
    let directory = test_directory(
        "broad_forms_naming_errors_doc_opaque_above_test_items_are_rejected_with_skip_tests",
    );
    write_file(
        &directory,
        "d.rs",
        concat!(
            "// yscope-linter: allow-file(DOC005): generated\n",
            "#[cfg(test)]\n",
            "mod tests {}\n",
            "// yscope-linter: allow-start(DOC005): generated\n",
            "#[test]\n",
            "fn checks() {}\n",
            "// yscope-linter: allow-end(DOC005)\n",
        ),
    );
    for args in [&["d.rs"][..], &["--skip-tests", "d.rs"]] {
        assert_eq!(
            invalid_suppression_positions(&directory, args),
            ["d.rs:1:1", "d.rs:4:1", "d.rs:7:1"],
            "{args:?}"
        );
    }
}

#[test]
fn errors_doc_opaque_selection_and_test_skipping() {
    let directory = test_directory("errors_doc_opaque_selection_and_test_skipping");
    write_file(&directory, "a.rs", OPAQUE_SITES);
    for rule in ["errors-doc-opaque", "DOC005", "DOC"] {
        assert_eq!(
            stdout_lines(&run(&directory, &["--rule", rule, "a.rs"], "")),
            OPAQUE_SITE_FINDINGS,
            "{rule}"
        );
    }
    let output = run(&directory, &["--rule", "errors-doc", "a.rs"], "");
    assert_eq!(output.status.code(), Some(0));

    let test_fn = concat!(
        "/// Checks.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Returned directly\n",
        "///\n",
        "/// * [`E`] if the value is an error.\n",
        "#[test]\n",
        "fn checks(value: Result<(), E>) -> Result<(), E> {\n",
        "    value?;\n",
        "    Ok(())\n",
        "}\n",
    );
    write_file(&directory, "b.rs", test_fn);
    let site = "b.rs:10:10: DOC005 errors-doc-opaque: `value?` forwards the parameter `value`, \
                which `errors-doc` can't attribute; confirm that `# Errors` documents its errors \
                with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or \
                name its source, such as with `.map_err(..)`";
    assert_eq!(stdout_lines(&run(&directory, &["b.rs"], "")), [site]);
    assert_eq!(
        stdout_lines(&run(&directory, &["--skip-tests=DOC005", "b.rs"], "")),
        Vec::<String>::new()
    );
    assert_eq!(
        stdout_lines(&run(&directory, &["--skip-tests=errors-doc", "b.rs"], "")),
        [site]
    );
}

#[test]
fn errors_doc_opaque_rejections_in_test_code_are_skipped_with_skip_tests() {
    let directory =
        test_directory("errors_doc_opaque_rejections_in_test_code_are_skipped_with_skip_tests");
    write_file(
        &directory,
        "c.rs",
        concat!(
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    fn helper() {\n",
            "        // yscope-linter: allow-start(DOC005): generated\n",
            "        g();\n",
            "        // yscope-linter: allow-end(DOC005)\n",
            "    }\n",
            "}\n",
            "// yscope-linter: allow(DOC): generated\n",
            "#[test]\n",
            "fn checks() {}\n",
            "fn other() {\n",
            "    // yscope-linter: allow-item(DOC005): generated\n",
            "    fn nested() {}\n",
            "}\n",
            "#[cfg(test)]\n",
            "impl S {\n",
            "    // yscope-linter: allow-item(DOC005): generated\n",
            "    fn f() {}\n",
            "}\n",
            "#[cfg(test)]\n",
            "trait T {\n",
            "    // yscope-linter: allow-item(DOC005): generated\n",
            "    fn f() {}\n",
            "}\n",
            "impl S {\n",
            "    #[test]\n",
            "    fn t() {\n",
            "        // yscope-linter: allow-item(DOC005): generated\n",
            "        fn nested() {}\n",
            "    }\n",
            "}\n",
            "trait U {\n",
            "    #[test]\n",
            "    fn t() {\n",
            "        // yscope-linter: allow-item(DOC005): generated\n",
            "        fn nested() {}\n",
            "    }\n",
            "}\n",
        ),
    );
    let all_rejections = [
        "c.rs:4:9",
        "c.rs:6:9",
        "c.rs:9:1",
        "c.rs:13:5",
        "c.rs:18:5",
        "c.rs:23:5",
        "c.rs:29:9",
        "c.rs:36:9",
    ];
    assert_eq!(
        invalid_suppression_positions(&directory, &["c.rs"]),
        all_rejections
    );
    for flag in ["--skip-tests=DOC005", "--skip-tests"] {
        assert_eq!(
            invalid_suppression_positions(&directory, &[flag, "c.rs"]),
            ["c.rs:13:5"],
            "{flag}"
        );
    }
    assert_eq!(
        invalid_suppression_positions(&directory, &["--skip-tests=errors-doc", "c.rs"]),
        all_rejections
    );

    write_file(&directory, "src/lib.rs", "#[cfg(test)]\nmod tests;\n");
    write_file(
        &directory,
        "src/tests.rs",
        "// yscope-linter: allow-file(DOC005): generated\nfn f() {}\n",
    );
    assert_eq!(
        invalid_suppression_positions(&directory, &["src/tests.rs"]),
        ["src/tests.rs:1:1"]
    );
    assert_eq!(
        invalid_suppression_positions(&directory, &["--skip-tests=DOC005", "src/tests.rs"]),
        Vec::<String>::new()
    );
}

#[test]
fn statement_allow_covers_findings_inside_an_unwrapped_closure() {
    let directory = test_directory("statement_allow_covers_findings_inside_an_unwrapped_closure");
    let allowed = concat!(
        "/// Starts the job.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`retry_with_backoff`]'s errors, which replace the attempts' errors.\n",
        "fn start(&self) -> Result<(), Error> {\n",
        "    // yscope-linter: allow(errors-doc): it replaces the attempts' errors with its own\n",
        "    retry_with_backoff(|| {\n",
        "        self.client.start_job()?;\n",
        "        Ok(())\n",
        "    })\n",
        "}\n",
    );
    write_file(&directory, "a.rs", allowed);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    let unsuppressed = allowed.replace(
        "    // yscope-linter: allow(errors-doc): it replaces the attempts' errors with its own\n",
        "",
    );
    write_file(&directory, "a.rs", &unsuppressed);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            "a.rs:10:32: DOC002 errors-doc: `start` forwards errors from `start_job`, but \
             `Forwarded from calls` has no bullet for it; add \"* [`<type>::start_job`]'s \
             errors.\", with the method's type or trait in place of `<type>`"
        ]
    );

    let with_site = allowed.replace(
        "        self.client.start_job()?;\n",
        "        self.client.start_job()?;\n        self.pending?;\n",
    );
    write_file(&directory, "a.rs", &with_site);
    assert_eq!(
        stdout_lines(&run(&directory, &["a.rs"], "")),
        [
            "a.rs:12:21: DOC005 errors-doc-opaque: `self.pending?` forwards the field \
             `self.pending`, which `errors-doc` can't attribute; confirm that `# Errors` \
             documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` on \
             its statement, or name its source, such as with `.map_err(..)`"
        ]
    );
}

#[test]
fn statement_allow_on_the_call_covers_a_let_closure_passed_by_name() {
    let directory =
        test_directory("statement_allow_on_the_call_covers_a_let_closure_passed_by_name");
    let allow =
        "    // yscope-linter: allow(errors-doc): it replaces the attempts' errors with its own\n";
    let allowed = concat!(
        "/// Starts the job.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`retry_with_backoff`]'s errors, which replace the attempts' errors.\n",
        "fn start(&self) -> Result<(), Error> {\n",
        "    let attempt = || {\n",
        "        if self.closed {\n",
        "            return Err(Error::Closed);\n",
        "        }\n",
        "        let job = self.client.create_job()?;\n",
        "        self.client.start_job(job)\n",
        "    };\n",
        "    // yscope-linter: allow(errors-doc): it replaces the attempts' errors with its own\n",
        "    retry_with_backoff(attempt)\n",
        "}\n",
    );
    let tried = allowed.replace(
        "    retry_with_backoff(attempt)\n",
        "    let started = retry_with_backoff(attempt)?;\n    Ok(started)\n",
    );
    let findings_at = |position: &str| {
        [
            format!(
                "a.rs:{position}: DOC002 errors-doc: `start` forwards errors from `create_job`, \
                 but `Forwarded from calls` has no bullet for it; add \"* \
                 [`<type>::create_job`]'s errors.\", with the method's type or trait in place of \
                 `<type>`"
            ),
            format!(
                "a.rs:{position}: DOC002 errors-doc: `start` forwards errors from `start_job`, \
                 but `Forwarded from calls` has no bullet for it; add \"* [`<type>::start_job`]'s \
                 errors.\", with the method's type or trait in place of `<type>`"
            ),
            format!(
                "a.rs:{position}: DOC002 errors-doc: `start` returns [`Error::Closed`] directly, \
                 but `Returned directly` has no bullet for it; add \"* [`Error::Closed`] if ...\""
            ),
        ]
    };
    for (source_text, position) in [(allowed, "16:5"), (tried.as_str(), "16:46")] {
        write_file(&directory, "a.rs", source_text);
        let output = run(&directory, &["a.rs"], "");
        assert_eq!(output.status.code(), Some(0), "`{source_text}`");
        assert_eq!(
            stdout_lines(&output),
            Vec::<String>::new(),
            "`{source_text}`"
        );

        write_file(&directory, "a.rs", &source_text.replace(allow, ""));
        assert_eq!(
            stdout_lines(&run(&directory, &["a.rs"], "")),
            findings_at(position),
            "`{source_text}`"
        );
    }

    let allowed_let = allowed.replace(allow, "").replace(
        "    let attempt = || {\n",
        &format!("{allow}    let attempt = || {{\n"),
    );
    write_file(&directory, "a.rs", &allowed_let);
    let mut expected = vec![
        "a.rs:9:5: LNT003 unused-suppression: this suppression of errors-doc covers no finding on \
         lines 10-16; remove it"
            .to_owned(),
    ];
    expected.extend(findings_at("17:5"));
    assert_eq!(stdout_lines(&run(&directory, &["a.rs"], "")), expected);
}

#[test]
fn statement_allow_on_the_call_covers_a_let_closure_called_by_name() {
    let directory =
        test_directory("statement_allow_on_the_call_covers_a_let_closure_called_by_name");
    let allow =
        "    // yscope-linter: allow(errors-doc): a closed client fails as `start_job` does\n";
    let allowed = concat!(
        "/// Starts the job.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`Client::start_job`]'s errors.\n",
        "fn start(&self) -> Result<JobId, Error> {\n",
        "    let attempt = |retries: u32| {\n",
        "        if self.closed {\n",
        "            return Err(Error::Closed);\n",
        "        }\n",
        "        let job = self.client.create_job(retries)?;\n",
        "        self.client.start_job(job)\n",
        "    };\n",
        "    // yscope-linter: allow(errors-doc): a closed client fails as `start_job` does\n",
        "    attempt(3)\n",
        "}\n",
    );
    let tried = allowed.replace(
        "    attempt(3)\n",
        "    let started = attempt(3)?;\n    Ok(started)\n",
    );
    let bound = allowed.replace(
        &format!("{allow}    attempt(3)\n"),
        &format!(
            "    let started = attempt(3);\n{allow}    let job_id = started?;\n    Ok(job_id)\n"
        ),
    );
    let findings_at = |position: &str| {
        [
            format!(
                "a.rs:{position}: DOC002 errors-doc: `start` forwards errors from `create_job`, \
                 but `Forwarded from calls` has no bullet for it; add \"* \
                 [`<type>::create_job`]'s errors.\", with the method's type or trait in place of \
                 `<type>`"
            ),
            format!(
                "a.rs:{position}: DOC002 errors-doc: `start` returns [`Error::Closed`] directly, \
                 but `Returned directly` has no bullet for it; add \"* [`Error::Closed`] if ...\""
            ),
        ]
    };
    for (source_text, position) in [
        (allowed, "16:5"),
        (tried.as_str(), "16:29"),
        (bound.as_str(), "17:25"),
    ] {
        write_file(&directory, "a.rs", source_text);
        let output = run(&directory, &["a.rs"], "");
        assert_eq!(output.status.code(), Some(0), "`{source_text}`");
        assert_eq!(
            stdout_lines(&output),
            Vec::<String>::new(),
            "`{source_text}`"
        );

        write_file(&directory, "a.rs", &source_text.replace(allow, ""));
        assert_eq!(
            stdout_lines(&run(&directory, &["a.rs"], "")),
            findings_at(position),
            "`{source_text}`"
        );
    }

    let allowed_let = allowed.replace(allow, "").replace(
        "    let attempt = |retries: u32| {\n",
        &format!("{allow}    let attempt = |retries: u32| {{\n"),
    );
    write_file(&directory, "a.rs", &allowed_let);
    let mut expected = vec![
        "a.rs:9:5: LNT003 unused-suppression: this suppression of errors-doc covers no finding on \
         lines 10-16; remove it"
            .to_owned(),
    ];
    expected.extend(findings_at("17:5"));
    assert_eq!(stdout_lines(&run(&directory, &["a.rs"], "")), expected);
}

#[test]
fn traced_spawns_leave_their_confirmations_and_values_subsection_unused() {
    let directory =
        test_directory("traced_spawns_leave_their_confirmations_and_values_subsection_unused");
    let phase_b = concat!(
        "/// Finishes the archive.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from values\n",
        "///\n",
        "/// * The indexing task's join error, as [`tokio::task::JoinError`].\n",
        "/// * The indexing task's errors, from [`run_indexer`].\n",
        "async fn finish() -> Result<(), Error> {\n",
        "    let indexer = tokio::spawn(run_indexer());\n",
        "    indexer.await??; // yscope-linter: allow(errors-doc-opaque): the indexer's errors\n",
        "    Ok(())\n",
        "}\n",
    );
    write_file(&directory, "a.rs", phase_b);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:5:1: DOC005 errors-doc-opaque: `finish` has no opaque site at its own depth, so \
             `## Forwarded from values` documents no error that leaves it; remove the subsection",
            "a.rs:11:18: DOC002 errors-doc: `finish` returns [`tokio::task::JoinError`] directly, \
             but `Returned directly` has no bullet for it; add \"* [`tokio::task::JoinError`] if \
             ...\"",
            "a.rs:11:19: DOC002 errors-doc: `finish` forwards errors from `run_indexer`, but \
             `Forwarded from calls` has no bullet for it; add \"* [`run_indexer`]'s errors.\"",
            "a.rs:11:22: LNT003 unused-suppression: this suppression of errors-doc-opaque covers \
             no finding on line 11; remove it",
        ]
    );

    let migrated = phase_b
        .replace(
            "/// ## Forwarded from values\n///\n/// * The indexing task's join error, as \
             [`tokio::task::JoinError`].\n/// * The indexing task's errors, from \
             [`run_indexer`].\n",
            "/// ## Returned directly\n///\n/// * [`tokio::task::JoinError`] if the indexing task \
             panics.\n///\n/// ## Forwarded from calls\n///\n/// * [`run_indexer`]'s errors.\n",
        )
        .replace(
            " // yscope-linter: allow(errors-doc-opaque): the indexer's errors",
            "",
        );
    write_file(&directory, "a.rs", &migrated);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn suppressions_of_infallible_closure_values_are_unused_and_unresolved_ones_are_covered() {
    let directory = test_directory(
        "suppressions_of_infallible_closure_values_are_unused_and_unresolved_ones_are_covered",
    );
    let source_text = concat!(
        "impl Jcb {\n",
        "    fn hook_context(&self, id: u64) -> HookContext {\n",
        "        HookContext::task(id)\n",
        "    }\n",
        "\n",
        "    /// Hits the hook.\n",
        "    ///\n",
        "    /// # Errors\n",
        "    ///\n",
        "    /// ## Forwarded from calls\n",
        "    ///\n",
        "    /// * [`Hooks::hit`]'s errors.\n",
        "    async fn hit(&self, id: u64) -> Result<(), Error> {\n",
        "        // yscope-linter: allow(errors-doc): the closure can't fail\n",
        "        Ok(self.hooks.hit(|| self.hook_context(id)).await?)\n",
        "    }\n",
        "\n",
        "    /// Registers the job.\n",
        "    ///\n",
        "    /// # Errors\n",
        "    ///\n",
        "    /// ## Forwarded from calls\n",
        "    ///\n",
        "    /// * [`Hooks::hit`]'s errors.\n",
        "    async fn register(&self, job_id: u64) -> Result<(), Error> {\n",
        "        // yscope-linter: allow(errors-doc): `HookContext::job` can't fail\n",
        "        Ok(self.hooks.hit(|| HookContext::job(job_id)).await?)\n",
        "    }\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["--rule", "errors-doc", "a.rs"], "");
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:14:9: LNT003 unused-suppression: this suppression of errors-doc covers no \
             finding on line 15; remove it"
        ]
    );
    let unsuppressed: String = source_text
        .split_inclusive('\n')
        .filter(|line| !line.contains("yscope-linter: allow"))
        .collect();
    write_file(&directory, "a.rs", &unsuppressed);
    let output = run(&directory, &["--rule", "errors-doc", "a.rs"], "");
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:25:61: DOC002 errors-doc: can't tell whether `HookContext::job` can fail: add \
             \"* [`HookContext::job`]'s errors.\" if it can, or declare the closure's return \
             type, as in `|..| -> T { .. }`, if it can't"
        ]
    );
}

#[test]
fn confirmations_of_sites_whose_sources_are_now_traced_are_unused() {
    let directory =
        test_directory("confirmations_of_sites_whose_sources_are_now_traced_are_unused");
    let source_text = concat!(
        "/// Counts the items.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`check`]'s errors.\n",
        "///\n",
        "/// ## Forwarded from values\n",
        "///\n",
        "/// * None.\n",
        "pub fn count(items: &[u8]) -> Result<usize, Outer> {\n",
        "    check(items)?;\n",
        "    let len: Result<usize, Inner> = Ok(items.len());\n",
        "    // yscope-linter: allow(errors-doc-opaque): always `Ok`\n",
        "    Ok(len?)\n",
        "}\n",
        "\n",
        "/// Runs the work in a task.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Returned directly\n",
        "///\n",
        "/// * [`tokio::task::JoinError`] if the task panics.\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`timeout`]'s errors.\n",
        "/// * [`work`]'s errors.\n",
        "pub async fn run(d: Duration) -> anyhow::Result<()> {\n",
        "    let h = tokio::spawn(work());\n",
        "    timeout(d, h).await???; // yscope-linter: allow(errors-doc-opaque): the task's \
         errors\n",
        "    Ok(())\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:9:1: DOC005 errors-doc-opaque: `count` has no opaque site at its own depth, so \
             `## Forwarded from values` documents no error that leaves it; remove the subsection",
            "a.rs:15:5: LNT003 unused-suppression: this suppression of errors-doc-opaque covers \
             no finding on line 16; remove it",
            "a.rs:33:29: LNT003 unused-suppression: this suppression of errors-doc-opaque covers \
             no finding on line 33; remove it",
        ]
    );
}

#[test]
fn call_bullets_are_matched_by_the_paths_that_the_files_imports_resolve() {
    let directory =
        test_directory("call_bullets_are_matched_by_the_paths_that_the_files_imports_resolve");
    let source_text = concat!(
        "use spider_core::JobState;\n",
        "\n",
        "use crate::storage;\n",
        "\n",
        "/// Converts a raw state.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`other::JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
        "fn convert(raw: i32) -> Result<JobState, ClientError> {\n",
        "    let proto_state = storage::JobState::try_from(raw)\n",
        "        .map_err(|error| ClientError::Transport(error.to_string()))?;\n",
        "    JobState::try_from(proto_state)\n",
        "        .map_err(|error| ClientError::Transport(error.to_string()))\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:11:1: DOC002 errors-doc: \"[`other::JobState::try_from`]'s errors\" names a \
             function whose errors `convert` never forwards; if it documents a call that \
             `convert` spells differently, write [`storage::JobState::try_from`] or \
             [`JobState::try_from`]",
            "a.rs:14:68: DOC002 errors-doc: `convert` maps errors from \
             `storage::JobState::try_from` into [`ClientError::Transport`], but `Forwarded from \
             calls` has no bullet for it; add \"* [`storage::JobState::try_from`]'s errors, as \
             [`ClientError::Transport`].\"",
            "a.rs:15:15: DOC002 errors-doc: `convert` maps errors from `JobState::try_from` into \
             [`ClientError::Transport`], but `Forwarded from calls` has no bullet for it; add \"* \
             [`JobState::try_from`]'s errors, as [`ClientError::Transport`].\"",
        ]
    );

    write_file(
        &directory,
        "a.rs",
        &source_text.replace(
            "/// * [`other::JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            concat!(
                "/// * [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
                "/// * [`JobState::try_from`]'s errors, as [`ClientError::Transport`].\n",
            ),
        ),
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn errors_the_fn_builds_are_named_by_their_outermost_constructor() {
    let directory = test_directory("errors_the_fn_builds_are_named_by_their_outermost_constructor");
    let source_text = concat!(
        "/// Appends a payload part.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Returned directly\n",
        "///\n",
        "/// * [`WireError::Overflow`] if the part is longer than `u32::MAX` bytes.\n",
        "pub fn append(n: usize) -> Result<u32, WireError> {\n",
        "    if n > u32::MAX as usize {\n",
        "        return Err(WireError::Overflow(String::new()));\n",
        "    }\n",
        "    Ok(0)\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());

    write_file(
        &directory,
        "a.rs",
        &source_text.replace(
            "* [`WireError::Overflow`] if the part is longer than `u32::MAX` bytes.",
            "* [`String`], as [`WireError::Overflow`], if the part is too long.",
        ),
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:7:1: DOC002 errors-doc: `append` returns [`WireError::Overflow`] directly \
             without converting it, but its bullet names [`String`] and says \", as \
             [`WireError::Overflow`]\"; name the error by its outermost constructor, as \"* \
             [`WireError::Overflow`] if ...\"",
        ]
    );
}

#[test]
fn bullets_naming_data_of_an_error_the_fn_builds_are_reported() {
    let directory = test_directory("bullets_naming_data_of_an_error_the_fn_builds_are_reported");
    let source_text = concat!(
        "/// Loads the state.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Returned directly\n",
        "///\n",
        "/// * [`Outer::State`] if the state is missing.\n",
        "/// * [`Inner::Missing`] if the state is missing.\n",
        "pub fn load(empty: bool) -> Result<(), Outer> {\n",
        "    if empty {\n",
        "        return Err(Outer::State(Inner::Missing));\n",
        "    }\n",
        "    Ok(())\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:8:1: DOC002 errors-doc: [`Inner::Missing`] names data of [`Outer::State`], \
             which is the head of the error that `load` builds; remove the bullet",
        ]
    );

    write_file(
        &directory,
        "a.rs",
        &source_text.replace("/// * [`Outer::State`] if the state is missing.\n", ""),
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:7:1: DOC002 errors-doc: [`Inner::Missing`] names data of [`Outer::State`], \
             which is the head of the error that `load` builds; remove the bullet",
            "a.rs:10:16: DOC002 errors-doc: `load` returns [`Outer::State`] directly, but \
             `Returned directly` has no bullet for it; add \"* [`Outer::State`] if ...\"",
        ]
    );
}

#[test]
fn a_callee_takes_one_bullet_and_anyhow_fns_take_no_as_clause() {
    let directory = test_directory("a_callee_takes_one_bullet_and_anyhow_fns_take_no_as_clause");
    let source_text = concat!(
        "/// Loads twice.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`load`]'s errors, as [`Error::Io`] or [`Error::Db`].\n",
        "pub fn two_maps() -> Result<(), Error> {\n",
        "    load().map_err(Error::Io)?;\n",
        "    load().map_err(Error::Db)\n",
        "}\n",
        "\n",
        "/// Encodes twice.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`encode`]'s errors.\n",
        "/// * [`encode`]'s errors, as [`anyhow::Error`].\n",
        "pub fn encode_twice(x: u8) -> anyhow::Result<Vec<u8>> {\n",
        "    let _first = encode(x)?;\n",
        "    encode(x).map_err(Into::into)\n",
        "}\n",
        "\n",
        "/// Loads.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`load`]'s errors, as [`Error::Io`].\n",
        "pub fn any() -> anyhow::Result<()> {\n",
        "    load().map_err(Error::Io)?;\n",
        "    Ok(())\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:7:1: DOC002 errors-doc: `two_maps` forwards errors from `load` in more than one \
             way (mapped into [`Error::Io`] and mapped into [`Error::Db`]), which takes no `as` \
             clause, but its bullet says \", as [`Error::Io`] or [`Error::Db`]\"; write \"* \
             [`load`]'s errors.\"",
            "a.rs:20:1: DOC002 errors-doc: \"[`encode`]'s errors, as [`anyhow::Error`]\" is \
             another bullet for [`encode`], which takes one bullet; remove it, and document its \
             errors with \"* [`encode`]'s errors.\"",
            "a.rs:32:1: DOC002 errors-doc: `any` is an `anyhow` fn, whose bullets take no `as` \
             clause, but \"[`load`]'s errors, as [`Error::Io`]\" has one; write \"* [`load`]'s \
             errors.\"",
        ]
    );

    write_file(
        &directory,
        "a.rs",
        &source_text
            .replace(
                "* [`load`]'s errors, as [`Error::Io`] or [`Error::Db`].",
                "* [`load`]'s errors.",
            )
            .replace("/// * [`encode`]'s errors, as [`anyhow::Error`].\n", "")
            .replace(
                "* [`load`]'s errors, as [`Error::Io`].",
                "* [`load`]'s errors.",
            ),
    );
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn issue_examples_of_constructor_closures_catch_all_arms_and_fns_that_cant_fail() {
    let directory = test_directory(
        "issue_examples_of_constructor_closures_catch_all_arms_and_fns_that_cant_fail",
    );
    write_file(
        &directory,
        "closure_variant.rs",
        concat!(
            "pub enum Error { NotFound(u64) }\n",
            "\n",
            "/// Waits.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Returned directly\n",
            "///\n",
            "/// * [`Error::NotFound`] if the job is missing.\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`wait`]'s errors.\n",
            "pub fn run(id: u64) -> Result<(), Error> {\n",
            "    wait(|| Error::NotFound(id))\n",
            "}\n",
        ),
    );
    write_file(
        &directory,
        "catch_all.rs",
        concat!(
            "/// Runs.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`write`]'s errors, as [`Failure::Local`].\n",
            "fn e() -> Result<(), Failure> {\n",
            "    match write() {\n",
            "        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),\n",
            "        result => result.map_err(Failure::Local)?,\n",
            "    }\n",
            "    Ok(())\n",
            "}\n",
        ),
    );
    write_file(
        &directory,
        "unit.rs",
        concat!(
            "/// Fails the job.\n",
            "///\n",
            "/// # Errors\n",
            "///\n",
            "/// ## Forwarded from calls\n",
            "///\n",
            "/// * [`update`]'s errors.\n",
            "pub async fn fail(msg: String) {\n",
            "    if let Err(e) = update(&msg).await {\n",
            "        tracing::error!(error = ?e, \"failed\");\n",
            "    }\n",
            "}\n",
        ),
    );
    let output = run(
        &directory,
        &[
            "--rule",
            "errors-doc",
            "--rule",
            "errors-doc-opaque",
            "closure_variant.rs",
            "catch_all.rs",
            "unit.rs",
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "unit.rs:3:1: DOC002 errors-doc: `fail` returns nothing, so it can't fail; remove its \
             `# Errors` section"
        ]
    );
}

#[test]
fn suppressions_of_constructor_closure_values_are_unused() {
    let directory = test_directory("suppressions_of_constructor_closure_values_are_unused");
    let source_text = concat!(
        "/// Waits.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`wait`]'s errors.\n",
        "pub fn run(id: u64) -> Result<(), Error> {\n",
        "    // yscope-linter: allow(errors-doc): a variant can't fail.\n",
        "    wait(|| Error::NotFound(id))\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:9:5: LNT003 unused-suppression: this suppression of errors-doc covers no \
             finding on line 10; remove it"
        ]
    );
}

#[test]
fn fn_header_allow_covers_the_stale_section_of_a_fn_that_cant_fail() {
    let directory =
        test_directory("fn_header_allow_covers_the_stale_section_of_a_fn_that_cant_fail");
    let source_text = concat!(
        "/// Fails the job.\n",
        "///\n",
        "/// # Errors\n",
        "///\n",
        "/// ## Forwarded from calls\n",
        "///\n",
        "/// * [`update`]'s errors.\n",
        "// yscope-linter: allow(errors-doc): the section is kept for the trait's readers.\n",
        "pub fn fail(msg: String) {\n",
        "    log(&msg);\n",
        "}\n",
    );
    write_file(&directory, "a.rs", source_text);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
    let unsuppressed: String = source_text
        .split_inclusive('\n')
        .filter(|line| !line.contains("yscope-linter: allow"))
        .collect();
    write_file(&directory, "a.rs", &unsuppressed);
    let output = run(&directory, &["a.rs"], "");
    assert_eq!(
        stdout_lines(&output),
        [
            "a.rs:3:1: DOC002 errors-doc: `fail` returns nothing, so it can't fail; remove its `# \
             Errors` section"
        ]
    );
}

#[test]
fn issue_examples_of_a_closures_return_and_an_anyhow_head_beside_a_context() {
    let directory =
        test_directory("issue_examples_of_a_closures_return_and_an_anyhow_head_beside_a_context");
    let returned = |bullet: &str| {
        format!(
            "pub enum Error {{ NotFound, Other }}\n\n/// Loads.\n///\n/// # Errors\n///\n/// ## \
             Forwarded from calls\n///\n/// * {bullet}\npub fn run3() -> Result<(), Error> {{\n    \
             load().map_err(|err| {{\n        if is_missing(&err) {{\n            return \
             Error::NotFound;\n        }}\n        Error::Other\n    }})?;\n    Ok(())\n}}\n"
        )
    };
    let context = |calls: &str| {
        format!(
            "use anyhow::Context;\n\n/// Loads the config.\n///\n/// # Errors\n///\n/// ## \
             Returned directly\n///\n/// * [`anyhow::Error`] if `enabled` is false.\n{calls}fn \
             load(enabled: bool, path: &std::path::Path) -> anyhow::Result<String> {{\n    \
             anyhow::ensure!(enabled, \"disabled\");\n    let text = \
             std::fs::read_to_string(path).context(\"failed to read\")?;\n    Ok(text)\n}}\n"
        )
    };
    write_file(
        &directory,
        "returned.rs",
        &returned("[`load`]'s errors, as [`Error::Other`]."),
    );
    write_file(&directory, "context.rs", &context(""));
    let args = [
        "--rule",
        "errors-doc",
        "--rule",
        "errors-doc-opaque",
        "returned.rs",
        "context.rs",
    ];
    let output = run(&directory, &args, "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "context.rs:12:71: DOC002 errors-doc: `load` forwards errors from \
             `std::fs::read_to_string`, but `Forwarded from calls` has no bullet for it; add \"* \
             [`std::fs::read_to_string`]'s errors.\"",
            "returned.rs:9:1: DOC002 errors-doc: `run3` forwards errors from `load` in more than \
             one way (mapped into [`Error::Other`] and mapped into [`Error::NotFound`]), which \
             takes no `as` clause, but its bullet says \", as [`Error::Other`]\"; write \"* \
             [`load`]'s errors.\"",
        ]
    );
    write_file(
        &directory,
        "returned.rs",
        &returned(
            "[`load`]'s errors, mapped into [`Error::NotFound`] when the item is missing and \
             into\n///   [`Error::Other`] otherwise.",
        ),
    );
    write_file(
        &directory,
        "context.rs",
        &context(
            "///\n/// ## Forwarded from calls\n///\n/// * [`std::fs::read_to_string`]'s errors.\n",
        ),
    );
    let output = run(&directory, &args, "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}

#[test]
fn issue_examples_of_builders_whose_body_errors_doc_cant_read() {
    let directory = test_directory("issue_examples_of_builders_whose_body_errors_doc_cant_read");
    let wait = |bullet: &str| {
        format!(
            "/// Waits.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// * \
             {bullet}\n///\n/// ## Forwarded from calls\n///\n/// * `read`'s errors.\npub fn \
             wait2(\n    read: impl FnOnce() -> Result<Option<u32>, Error>,\n    not_found: impl \
             FnOnce() -> Error,\n) -> Result<u32, Error> {{\n    let Some(v) = read()? else \
             {{\n        return Err(not_found());\n    }};\n    Ok(v)\n}}\n"
        )
    };
    let load = |bullet: &str| {
        format!(
            "use crate::errors;\n\n/// Loads a library.\n///\n/// # Errors\n///\n/// ## Returned \
             directly\n///\n/// * {bullet}\npub fn load(version: u32) -> Result<u32, \
             ExecutorError> {{\n    if version != 1 {{\n        return \
             Err(ExecutorError::incompatible_version(version, 1));\n    }}\n    Ok(version)\n}}\n"
        )
    };
    let pick = |bullet: &str, allow: &str| {
        format!(
            "/// Picks a value.\n///\n/// # Errors\n///\n/// ## Returned directly\n///\n/// * \
             [`Error::Empty`] if `values` is empty.{bullet}\npub fn pick(values: &[u32], \
             not_found: impl Fn() -> Error) -> Result<u32, Error> {{\n    if values.is_empty() \
             {{\n        return Err(Error::Empty);\n    }}\n    let first = \
             values.first().copied().ok_or_else(&not_found)?;{allow}\n    Ok(first)\n}}\n"
        )
    };
    write_file(
        &directory,
        "wait.rs",
        &wait("[`Other::Mongo`] if the job doesn't exist."),
    );
    write_file(
        &directory,
        "load.rs",
        &load("[`ExecutorError::IncompatibleVersion`] if `version` isn't 1."),
    );
    write_file(
        &directory,
        "pick.rs",
        &pick(
            "",
            " // yscope-linter: allow(errors-doc-opaque): `not_found` builds an `Error`",
        ),
    );
    let args = [
        "--rule",
        "errors-doc",
        "--rule",
        "errors-doc-opaque",
        "wait.rs",
        "load.rs",
        "pick.rs",
    ];
    let output = run(&directory, &args, "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout_lines(&output),
        [
            "load.rs:9:1: DOC002 errors-doc: `load` returns the error that \
             `ExecutorError::incompatible_version` builds, but its bullet has no `returned from` \
             clause; write \"* [`ExecutorError`] returned from \
             [`ExecutorError::incompatible_version`] if ...\"",
            "pick.rs:12:41: DOC002 errors-doc: `pick` returns the error that `not_found` builds, \
             but `Returned directly` has no bullet for it; add \"* [`Error`] returned from \
             `not_found` if ...\"",
            "pick.rs:12:66: LNT003 unused-suppression: this suppression of errors-doc-opaque \
             covers no finding on line 12; remove it",
            "wait.rs:7:1: DOC002 errors-doc: [`Other::Mongo`] is documented under `Returned \
             directly`, but `wait2` never returns it directly; remove the bullet, or document the \
             call that returns it under `Forwarded from calls`",
            "wait.rs:17:16: DOC002 errors-doc: `wait2` returns the error that `not_found` builds, \
             but `Returned directly` has no bullet for it; add \"* [`Error`] returned from \
             `not_found` if ...\"",
        ]
    );
    write_file(
        &directory,
        "wait.rs",
        &wait("[`Error`] returned from `not_found` if the job doesn't exist."),
    );
    write_file(
        &directory,
        "load.rs",
        &load(
            "[`ExecutorError`] returned from [`ExecutorError::incompatible_version`] if \
             `version`\n///   isn't 1.",
        ),
    );
    write_file(
        &directory,
        "pick.rs",
        &pick(
            "\n/// * [`Error`] returned from `not_found` if `values` has no first value.",
            "",
        ),
    );
    let output = run(&directory, &args, "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
}
