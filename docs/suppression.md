# Suppression comments

A suppression comment silences the findings of one or more rules in part of a file. Use one when a
rule is wrong for that code, and say why in the reason.

## Contents

* [Syntax](#syntax)
* [`allow`: a line, a comment block or a fn](#allow-a-line-a-comment-block-or-a-fn)
* [`allow-item`: a whole item](#allow-item-a-whole-item)
* [`allow-start` and `allow-end`: a region](#allow-start-and-allow-end-a-region)
* [`allow-file`: the whole file](#allow-file-the-whole-file)
* [Rules confirmed one statement at a time](#rules-confirmed-one-statement-at-a-time)
* [Invalid suppressions](#invalid-suppressions)
* [Unused suppressions](#unused-suppressions)
  * [Deprecated rules](#deprecated-rules)
* [Meta codes](#meta-codes)
* [Suppressions with `--diff` and `FILE:RANGES`](#suppressions-with---diff-and-fileranges)

## Syntax

There are five forms:

```text
// yscope-linter: allow(<rule-id>[, <rule-id>]...): <reason>
// yscope-linter: allow-item(<rule-id>[, <rule-id>]...): <reason>
// yscope-linter: allow-start(<rule-id>[, <rule-id>]...): <reason>
// yscope-linter: allow-end(<rule-id>[, <rule-id>]...)
// yscope-linter: allow-file(<rule-id>[, <rule-id>]...): <reason>
```

* A suppression is a plain `//` comment whose text starts with `yscope-linter:`. A `///` or `//!`
  comment is never a suppression, so a suppression can't leak into rustdoc.
* Each `<rule-id>` is a rule name, such as `type-params-doc`, its code, such as `DOC003`, or a set
  prefix, `DOC` or `ORG`, which names every rule of the set but
  [`errors-doc-opaque`](#rules-confirmed-one-statement-at-a-time). The [rule
  index](rules/README.md) lists the names and codes. A suppression may name several, separated by
  commas.
* Names are lowercase, and codes and set prefixes uppercase. A lowercase code such as `doc003` is an
  unknown rule.
* Every form but `allow-end` needs a reason after `):`. The reason must not be blank. `allow-end`
  may have one too.
* The reason starts on the suppression's line. A reason that starts only on the next line is
  missing.
* The reason of an own-line suppression continues on the next `//` line of its comment block when
  the line above it is full: the next line's first word doesn't fit on it within the width. Fill is
  measured as [`comment-greedy-wrap`](rules/comment-greedy-wrap.md) measures it, at the same width
  (`--width`, 100 by default), and a code span or a link counts as one word. The reason goes on
  while each of its lines is full, and ends at the first line that doesn't continue it:
  * An empty `//` line always ends the reason.
  * Another suppression is a suppression of its own, stacked on this one.
  * Any other line starts what the suppression covers. Indentation plays no part.
* Only an own-line suppression with a reason continues. A trailing suppression, an `allow-end`
  without a reason and an invalid suppression continue on no line.
* Spaces after `yscope-linter:`, around each rule ID and before the `:` of the reason are optional.
  There must be no space between the form and its `(`.
* A suppression comment and the lines its reason continues on are never part of a
  `comment-greedy-wrap` paragraph. They also end the comment block they are in.

A good reason says why the rule is wrong here, not what the rule checks:

```text
// yscope-linter: allow(comment-greedy-wrap): a hand-aligned frame layout
// yscope-linter: allow(errors-doc): the errors come from the callback the caller provides
```

A code works the same as the name it stands for, and a set as the names of its rules, except that
`DOC` doesn't stand for `errors-doc-opaque` (see [Rules confirmed one statement at a
time](#rules-confirmed-one-statement-at-a-time)):

```text
// yscope-linter: allow(DOC003): the parameters are documented on the trait
// yscope-linter: allow-file(ORG): the module order is generated
```

A long reason can be wrapped by rustfmt's `wrap_comments` or by hand. rustfmt fills each line before
it starts the next, so the reason it wraps is still one reason. A reason wrapped by hand must fill
its lines the same way:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::insert`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    self.store.insert(&job)?;
    // yscope-linter: allow(errors-doc): the audit log documents its own errors, and the caller
    // reports them to the user
    self.audit
        .record(&job)
        .await?;
    Ok(())
}
```

In a field or parameter list, rustfmt wraps comments one column early (see [Running with
rustfmt](rules/comment-greedy-wrap.md#running-with-rustfmt)). A reason that it wraps there can end
one column short of full, which ends the reason. Reword the reason if that happens.

The continuation lines belong to the suppression, so what the suppression covers starts after them.
A line that isn't full ends the reason, so a comment block right after a short reason is what an
`allow` covers:

```rust
fn f() {
    // yscope-linter: allow(comment-greedy-wrap): the sample below is aligned by hand
    // magic   4 bytes
    // length  4 bytes
}
```

Separating a covered comment block from the reason with an empty `//` line is recommended. It is
needed when the reason's last line is full, since the block's first line would then continue the
reason. It also keeps rustfmt from joining the end of an overlong reason with the block's first
line when it wraps the reason:

```rust
fn f() {
    // yscope-linter: allow(comment-greedy-wrap): the frame layout below is copied by hand from the
    // protocol specification
    //
    // Layout of a frame:
    // magic   4 bytes
    // length  4 bytes
}
```

## `allow`: a line, a comment block or a fn

What an `allow` covers depends on where it is:

* A trailing `allow`, after code on its line, covers that line.
* An own-line `allow` covers the next unit. The unit starts at the first line after it that isn't
  another own-line suppression or a line that a reason continues on:
  * If that line is an own-line comment, the unit is the whole comment block that starts there.
  * If a statement starts at that line's first token, or the line is among a statement's
    attributes, the unit runs through the statement's last line.
  * Otherwise, the unit is that one line.
* Stacked own-line suppressions all cover the same unit.
* For the docstring rules `errors-doc`, `type-params-doc`, `trait-params-doc` and
  `tuple-returns-doc`, a covered line anywhere in an item's header covers every finding of the item.
  The header runs from the item's first attribute or doc line through the item's own first line,
  such as its `fn` line.

A statement is a `let`, an expression statement with or without a `;`, including a block's tail
expression, or a macro statement such as `println!(..);`. Statements nested in blocks and closures
count too. An item, such as a fn, a `const` or a fn nested in a body, isn't a statement: use
[`allow-item`](#allow-item-a-whole-item) to cover all of it. The statements are found in the syntax
tree, so in a file that fails to lex or parse, the unit is one line.

An own-line `allow` above a comment block covers the whole block:

```rust
fn f() {
    // yscope-linter: allow(comment-greedy-wrap): a hand-aligned frame layout
    // Layout of a frame:
    // magic   4 bytes
    // length  4 bytes
}
```

Without the suppression, the layout is flagged:

```rust
fn f() {
    // Layout of a frame:
    // magic   4 bytes
    // length  4 bytes
}
```

```console
$ yscope-linter example.rs
example.rs:2:5: DOC001 comment-greedy-wrap: line is 25 columns wide and the next line's first word `magic` (5 columns) fits within 100; move it up
example.rs:3:5: DOC001 comment-greedy-wrap: line is 22 columns wide and the next line's first word `length` (6 columns) fits within 100; move it up
```

An own-line `allow` above a statement covers the whole statement. An `errors-doc` finding for a `?`
is at the `?`, so on a multi-line chain it is on the statement's last line, which the `allow` covers
too:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::insert`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    self.store.insert(&job)?;
    // yscope-linter: allow(errors-doc): the audit log documents its own errors
    self.audit
        .record(&job)
        .await?;
    Ok(())
}
```

A trailing `allow` on the line with the `?`, `.await?; // yscope-linter: allow(errors-doc): ...`,
covers it too.

If the statement has no finding, the `allow` is unused, and the message names the statement's lines:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::insert`]'s errors.
/// * [`Audit::record`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    self.store.insert(&job)?;
    // yscope-linter: allow(errors-doc): the audit log documents its own errors
    self.audit
        .record(&job)
        .await?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:11:5: LNT003 unused-suppression: this suppression of errors-doc covers no finding on lines 12-14; remove it
```

A statement with a block, such as an `if`, a `match`, a loop, or a `let` that holds a closure, runs
through its closing brace. So an `allow` above it covers every finding of its rules in the whole
block. To cover one finding inside, put the `allow` above the inner statement.

An `allow` inside a statement covers only the next line, since no statement starts there:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::insert`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    self.store.insert(&job)?;
    self.audit
        // yscope-linter: allow(errors-doc): the audit log documents its own errors
        .record(&job)
        .await?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:11:9: LNT003 unused-suppression: this suppression of errors-doc covers no finding on line 12; remove it
example.rs:13:15: DOC002 errors-doc: `run` forwards errors from `record`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::record`]'s errors.", with the method's type or trait in place of `<type>`
```

The statements inside a macro's body, such as the body of `select!` or `stream!`, aren't found,
since `syn` doesn't parse macro bodies. So an `allow` inside the body covers one line. An `allow`
above the whole macro statement covers all of it.

An `allow` above a fn's docstring, or between the docstring and the `fn` line, covers every
`errors-doc` finding of the fn:

```rust
use crate::steps::compress;

/// Runs the compression step.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`compress`]'s errors.
// yscope-linter: allow(errors-doc): `execute` returns the errors of the step it runs
fn run(config: &Config) -> Result<(), Error> {
    execute(config, compress)
}
```

Without it, the bullet for `compress` would be stale and `execute` missing, since only the callee
forwards a call's errors, and a fn passed to it by name isn't the call.

The next unit starts right after the suppression. So an `allow` followed by an empty line covers
only that empty line, and the comment below it is still checked:

```rust
fn f() {
    // yscope-linter: allow(comment-greedy-wrap): a diagram follows

    // a
    // b
}
```

```console
$ yscope-linter example.rs
example.rs:2:5: LNT003 unused-suppression: this suppression of comment-greedy-wrap covers no finding on line 3; remove it
example.rs:4:5: DOC001 comment-greedy-wrap: line is 8 columns wide and the next line's first word `b` (1 column) fits within 100; move it up
```

## `allow-item`: a whole item

An `allow-item` covers an item from its first attribute or doc line through its last line, including
every comment inside it.

* It must be an own-line comment.
* It goes directly above the item, or among the item's attributes and doc comments.
* Items are fns, impls, traits, inline modules, structs, enums, unions, consts, statics, type
  aliases and `macro_rules!` definitions. The fns, consts and types of impls and traits are items
  too.
* The outermost item that starts there is covered. So an `allow-item` above an impl covers the whole
  impl, and one above a method covers only that method.
* The file must parse, since the item is located in its syntax tree.

```rust
// yscope-linter: allow-item(comment-greedy-wrap): legacy comments, reflowed in a follow-up
impl Runner {
    /// Starts the runner and
    /// waits.
    fn start(&self) {
        // A comment that ends
        // early.
    }
}

impl Other {
    /// Not covered, so this
    /// is flagged.
    fn other(&self) {}
}
```

```console
$ yscope-linter example.rs
example.rs:12:5: DOC001 comment-greedy-wrap: line is 28 columns wide and the next line's first word `is` (2 columns) fits within 100; move it up
```

Among the attributes and doc comments of a fn:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::insert`]'s errors.
// yscope-linter: allow-item(errors-doc): the audit log documents its own errors
#[inline]
fn run(&self, job: Job) -> Result<(), Error> {
    self.store.insert(&job)?;
    self.audit.record(&job)?;
    Ok(())
}
```

Above one method of an impl:

```rust
impl Runner {
    // yscope-linter: allow-item(comment-greedy-wrap): kept as in the upstream source
    /// Starts the runner and
    /// waits.
    fn start(&self) {}

    /// Stops the runner and
    /// waits.
    fn stop(&self) {}
}
```

```console
$ yscope-linter example.rs
example.rs:7:5: DOC001 comment-greedy-wrap: line is 28 columns wide and the next line's first word `waits.` (6 columns) fits within 100; move it up
```

## `allow-start` and `allow-end`: a region

A region covers the lines strictly between an `allow-start` and the next `allow-end` that names the
same rule.

* Regions are matched per rule. Each rule of an `allow-start` opens a region, and the next
  `allow-end` that names the rule closes it.
* An `allow-end` needs no reason.
* Regions of different rules may overlap.

```rust
// yscope-linter: allow-start(comment-greedy-wrap): copied verbatim from the protocol spec
// The frame starts with a
// header.
fn a() {}
// The header holds the
// length.
fn b() {}
// yscope-linter: allow-end(comment-greedy-wrap)
// This comment is after the
// region.
fn c() {}
```

```console
$ yscope-linter example.rs
example.rs:9:1: DOC001 comment-greedy-wrap: line is 28 columns wide and the next line's first word `region.` (7 columns) fits within 100; move it up
```

One `allow-start` can open regions for both rules, which separate `allow-end`s close:

```rust
// yscope-linter: allow-start(errors-doc, comment-greedy-wrap): generated by the build script
// A comment that ends
// early.
// yscope-linter: allow-end(comment-greedy-wrap)
// Another comment that ends
// early.
/// Loads.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`open`]'s errors.
fn load() -> Result<(), Error> {
    read()
}
// yscope-linter: allow-end(errors-doc)
```

```console
$ yscope-linter example.rs
example.rs:5:1: DOC001 comment-greedy-wrap: line is 28 columns wide and the next line's first word `early.` (6 columns) fits within 100; move it up
```

## `allow-file`: the whole file

An `allow-file` covers the whole file. It must be in the file header, before the first item. Only
these may come before it:

* Blank lines and plain comments, including block comments.
* Inner doc comments, `//!` and `/*! */`.
* Inner attributes, such as `#![allow(clippy::all)]`.

An outer doc comment, `///`, or an outer attribute, `#[..]`, belongs to the first item, so it ends
the header.

```rust
//! Bindings generated from the protocol schema.
#![allow(clippy::all)]
// yscope-linter: allow-file(comment-greedy-wrap): the bindings are generated

/// A comment that ends
/// early.
fn f() {}
```

## Rules confirmed one statement at a time

The sites of [`errors-doc-opaque`](rules/errors-doc-opaque.md) are confirmed one statement at a
time, by a reviewer who checks where each site's errors go. Only an `allow` that names the rule by
its name, `errors-doc-opaque`, or its code, `DOC005`, and covers one statement confirms a site:

* An own-line `allow` above the statement, which covers the statement through its end, as
  [`allow`: a line, a comment block or a fn](#allow-a-line-a-comment-block-or-a-fn) describes.
* A trailing `allow`, which covers only its own line, so it must be on the line of the site: the
  line of its `?`, or of the start of the returned expression. Only the own-line form covers every
  line of a statement that spans several.

```rust
/// Flushes the store.
///
/// # Errors
///
/// ## Forwarded from values
///
/// * The errors of the store's pending and flush results.
fn f(store: &Store) -> Result<(), Error> {
    // yscope-linter: allow(errors-doc-opaque): becomes `Error::Pending` through `From`
    let pending = store.pending?;
    store.flush_result?; // yscope-linter: allow(DOC005): becomes `Error::Flush` through `From`
    Ok(())
}
```

A confirmation at the fn's own depth also makes `errors-doc-opaque` require the fn's
`## Forwarded from values` subsection, and a subsection without one is reported, as [`Forwarded
from values`](rules/errors-doc-opaque.md#forwarded-from-values) describes. These findings are on
the docstring, in the fn's header, where no confirmation can go, so they are fixed in the section.

Every other form that names the rule is an `invalid-suppression` for it, and covers nothing for it.
The rest of the suppression stays valid, and still covers the findings of the other rules it names:

* An `allow` in a fn's header, from its first attribute or doc line through its `fn` line. Such an
  `allow` covers every finding of the fn for the other rules. A trailing `allow` on the line of a
  one-line fn is in its header too.
* `allow-item`, `allow-start`, `allow-end` and `allow-file`. A region whose start or end names only
  this rule isn't opened or closed, so it isn't reported as unmatched.
* A set prefix, such as `allow(DOC)`, which doesn't name the rule. `allow(DOC, errors-doc-opaque)`
  names it. In any other form, or in an `allow` in a fn's header, naming the rule would be rejected
  too, so the message asks for the set's other rules instead, such as
  `allow-file(DOC001, DOC002, DOC003, DOC004, DOC006)`, which covers them without naming this rule.

```rust
// yscope-linter: allow-file(errors-doc-opaque): reason
// yscope-linter: allow(errors-doc-opaque): reason
fn f(store: &Store) -> Result<(), Error> {
    // yscope-linter: allow-start(DOC005): reason
    let pending = store.pending?;
    // yscope-linter: allow-end(DOC005)
    // yscope-linter: allow(DOC): reason
    store.flush_result?;
    Ok(())
}
```

```console
$ yscope-linter --rule errors-doc-opaque example.rs
example.rs:1:1: LNT002 invalid-suppression: `allow-file` can't confirm `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line above the statement, or at the end of the line of the site
example.rs:2:1: LNT002 invalid-suppression: an `allow` in a fn's header can't confirm `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line above the statement, or at the end of the line of the site, splitting a one-line fn first
example.rs:4:5: LNT002 invalid-suppression: `allow-start` can't confirm `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line above the statement, or at the end of the line of the site
example.rs:6:5: LNT002 invalid-suppression: `allow-end` can't confirm `errors-doc-opaque` (DOC005) sites, which are confirmed one statement at a time; put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line above the statement, or at the end of the line of the site
example.rs:7:5: LNT002 invalid-suppression: the set `DOC` doesn't name `errors-doc-opaque` (DOC005), whose sites are confirmed one statement at a time; name it by its name or code
```

The fn above has no `# Errors` section, so the rule reports no site of it.

A set prefix in a form that can't confirm the rule asks for the set's other rules:

```rust
// yscope-linter: allow-file(DOC): the bindings are generated
/// Doc.
fn f() {}
```

```console
$ yscope-linter --rule errors-doc-opaque example.rs
example.rs:1:1: LNT002 invalid-suppression: the set `DOC` doesn't name `errors-doc-opaque` (DOC005), whose sites are confirmed one statement at a time, which `allow-file` can't do; name the set's other rules instead (`DOC001`, `DOC002`, `DOC003`, `DOC004`, `DOC006`), and for each site, put `// yscope-linter: allow(errors-doc-opaque): <reason>` on its own line above the statement, or at the end of the line of the site
```

These rejections are reported only where `errors-doc-opaque` runs. A run with `--rule ORG`, or with
a `rules` setting without the rule, doesn't report them. Neither does test code that the rule skips
with `--skip-tests` or a `skip-tests` list that names it: a `#[test]` fn, a `#[cfg(test)]` item with
the `allow` and `allow-item` comments directly above it, or an out-of-line test module. An
`allow-file`, `allow-start` or `allow-end` above a test item is still reported.

## Invalid suppressions

A plain comment that starts with `yscope-linter:` but isn't a valid suppression is an
`invalid-suppression`. It suppresses nothing.

```rust
fn f() {}
// yscope-linter: allow(errors-doc)
// yscope-linter: allow(errors-doc):
// yscope-linter: allow(): reason
// yscope-linter: allow(errors-doc,): reason
// yscope-linter: allow-block(errors-doc): reason
// yscope-linter: allow(errors_doc): reason
// yscope-linter: allow(parse-error): reason
// yscope-linter: allow-end(errors-doc) reason
```

```console
$ yscope-linter example.rs
example.rs:2:1: LNT002 invalid-suppression: malformed suppression; expected `// yscope-linter: allow(<rule-id>[, <rule-id>]...): <reason>`
example.rs:3:1: LNT002 invalid-suppression: suppression needs a reason after `):`; expected `// yscope-linter: allow(<rule-id>[, <rule-id>]...): <reason>`
example.rs:4:1: LNT002 invalid-suppression: suppression names no rule; expected `// yscope-linter: allow(<rule-id>[, <rule-id>]...): <reason>`
example.rs:5:1: LNT002 invalid-suppression: malformed suppression; expected `// yscope-linter: allow(<rule-id>[, <rule-id>]...): <reason>`
example.rs:6:1: LNT002 invalid-suppression: unknown suppression form `allow-block`; expected one of `allow`, `allow-item`, `allow-start`, `allow-end`, `allow-file`
example.rs:7:1: LNT002 invalid-suppression: unknown rule `errors_doc`; expected a rule name or code, one of comment-greedy-wrap (DOC001), errors-doc (DOC002), errors-doc-opaque (DOC005), symbol-order (ORG001), trait-params-doc (DOC004), tuple-returns-doc (DOC006), type-params-doc (DOC003), or a set, one of DOC, ORG
example.rs:8:1: LNT002 invalid-suppression: `parse-error` is not a rule and can't be suppressed
example.rs:9:1: LNT002 invalid-suppression: malformed suppression; expected `// yscope-linter: allow-end(<rule-id>[, <rule-id>]...)`
```

A suppression in the wrong place is invalid too:

```rust
fn f() {} // yscope-linter: allow-item(errors-doc): reason
// yscope-linter: allow-item(errors-doc): reason

fn g() {}
fn h() {
    // yscope-linter: allow-item(errors-doc): reason
    let a = 1;
}
// yscope-linter: allow-file(errors-doc): reason
```

```console
$ yscope-linter example.rs
example.rs:1:11: LNT002 invalid-suppression: an `allow-item` suppression can't follow code on its line; put it on its own line directly above an item, or among the item's attributes and doc comments
example.rs:2:1: LNT002 invalid-suppression: no item directly follows this `allow-item` suppression; put it on its own line directly above an item, or among the item's attributes and doc comments
example.rs:6:5: LNT002 invalid-suppression: no item directly follows this `allow-item` suppression; put it on its own line directly above an item, or among the item's attributes and doc comments
example.rs:9:1: LNT002 invalid-suppression: an `allow-file` suppression must be in the file header, before the first item and its attributes and doc comments
```

So are unmatched regions:

* An `allow-start` that no `allow-end` closes is reported at the `allow-start`.
* An `allow-end` that names a rule without an open region is reported at the `allow-end`.
* A second `allow-start` for a rule whose region is still open is reported. The first region stays
  open.

```rust
// yscope-linter: allow-start(comment-greedy-wrap): reason
// yscope-linter: allow-start(comment-greedy-wrap): reason
// A comment that ends
// early.
// yscope-linter: allow-end(comment-greedy-wrap)
// yscope-linter: allow-end(comment-greedy-wrap)
// yscope-linter: allow-start(errors-doc): reason
fn g() {}
```

```console
$ yscope-linter example.rs
example.rs:2:1: LNT002 invalid-suppression: `comment-greedy-wrap` already has a region open from line 1; end it with `allow-end` first
example.rs:6:1: LNT002 invalid-suppression: this `allow-end` of comment-greedy-wrap closes no open region; open it with `allow-start` first
example.rs:7:1: LNT002 invalid-suppression: this `allow-start` of errors-doc has no matching `allow-end`; close it with `// yscope-linter: allow-end(errors-doc)`
```

When a file fails to lex or parse, its items can't be located, so every `allow-item` in it is
invalid:

```rust
// yscope-linter: allow-item(errors-doc): reason
fn f( {}
```

```console
$ yscope-linter example.rs
example.rs:1:1: LNT002 invalid-suppression: can't locate the item of this `allow-item` suppression: syn failed to parse the file (cannot parse string into token stream)
example.rs:2:5: LNT001 parse-error: syn failed to parse the file (cannot parse string into token stream); errors-doc, errors-doc-opaque, symbol-order, trait-params-doc, tuple-returns-doc, type-params-doc are skipped
```

A `///` or `//!` comment that looks like a suppression is a doc line, not an invalid suppression. It
suppresses nothing, and `comment-greedy-wrap` checks it as prose.

## Unused suppressions

A valid suppression that covers no finding is an `unused-suppression`. Remove it, or move it to the
code it was meant for.

```rust
// yscope-linter: allow-file(errors-doc): reason
// yscope-linter: allow(comment-greedy-wrap): reason
// A comment that is already filled.
// yscope-linter: allow-item(comment-greedy-wrap): reason
fn f() {
}
// yscope-linter: allow-start(comment-greedy-wrap): reason
fn g() {}
// yscope-linter: allow-end(comment-greedy-wrap)
```

```console
$ yscope-linter example.rs
example.rs:1:1: LNT003 unused-suppression: this `allow-file` suppression of errors-doc covers no finding in the file; remove it
example.rs:2:1: LNT003 unused-suppression: this suppression of comment-greedy-wrap covers no finding on line 3; remove it
example.rs:4:1: LNT003 unused-suppression: this `allow-item` suppression of comment-greedy-wrap covers no finding in its item on lines 5-6; remove it
example.rs:7:1: LNT003 unused-suppression: this region suppression of comment-greedy-wrap covers no finding between lines 7 and 9; remove it
```

* A region is reported at its `allow-start`.
* A suppression is reported as unused only when every rule it names is enabled. So the run below,
  with only `comment-greedy-wrap` enabled, doesn't report the `allow-file(errors-doc)`.
* A suppression that names two rules is used when it covers a finding of either.
* A set prefix names every rule of the set but `errors-doc-opaque`. So `allow(DOC)` is reported as
  unused only when every other `DOC` rule is enabled. When `errors-doc-opaque` runs too, the same
  comment is also an `invalid-suppression` for it, as [Rules confirmed one statement at a
  time](#rules-confirmed-one-statement-at-a-time) describes.

```rust
// yscope-linter: allow-file(errors-doc): reason
// yscope-linter: allow(comment-greedy-wrap): reason
// A comment that is already filled.
// yscope-linter: allow-item(comment-greedy-wrap): reason
fn f() {
}
// yscope-linter: allow-start(comment-greedy-wrap): reason
fn g() {}
// yscope-linter: allow-end(comment-greedy-wrap)
```

```console
$ yscope-linter --rule comment-greedy-wrap example.rs
example.rs:2:1: LNT003 unused-suppression: this suppression of comment-greedy-wrap covers no finding on line 3; remove it
example.rs:4:1: LNT003 unused-suppression: this `allow-item` suppression of comment-greedy-wrap covers no finding in its item on lines 5-6; remove it
example.rs:7:1: LNT003 unused-suppression: this region suppression of comment-greedy-wrap covers no finding between lines 7 and 9; remove it
```

### Deprecated rules

A deprecated rule never reports a finding, so a suppression can't cover anything for it. Naming one,
by name or by code, is still valid, and each deprecated rule a suppression names is an
`unused-suppression` at the suppression comment, whatever rules are enabled:

```text
example.rs:3:1: LNT003 unused-suppression: `old-rule` (DOC009) is deprecated and never reports a finding; remove it from this suppression
```

The suppression still covers the findings of the other rules it names. A set prefix never names a
deprecated rule. See the [deprecation policy](rules/README.md#deprecation-policy).

## Meta codes

These codes belong to no rule. They are always on, and no suppression can silence them:

* `LNT001 parse-error`: a file that can't be lexed, or that `syn` can't parse. For a lex error, only
  the comments before it are checked. For a `syn` error, `errors-doc` skips the file.
* `LNT002 invalid-suppression`: a malformed or misplaced suppression.
* `LNT003 unused-suppression`: a suppression that covered no finding, or a deprecated rule that a
  suppression names.

Naming a meta code in a suppression, by name, by code or by the `LNT` prefix, is an
`invalid-suppression`.

## Suppressions with `--diff` and `FILE:RANGES`

`--diff` and `FILE:RANGES` select lines. Suppressions apply first, and the line filter applies after
them:

* A suppression on an unselected line still silences the findings it covers.
* An `unused-suppression` or `invalid-suppression` is reported only when the suppression's own line
  is selected.
* A rule's finding is kept when its anchor touches a selected line. For `comment-greedy-wrap`, the
  anchor is the under-filled line and the next line. For `errors-doc`, `type-params-doc`,
  `trait-params-doc` and `tuple-returns-doc`, it is the whole item.

In this file, the suppression on line 2 is unused, and the comment on lines 4 and 5 is flagged:

```rust
fn f() {}
// yscope-linter: allow(errors-doc): this one is unused
fn g() {}
// A comment that ends
// early.
```

```console
$ yscope-linter example.rs:5
example.rs:4:1: DOC001 comment-greedy-wrap: line is 22 columns wide and the next line's first word `early.` (6 columns) fits within 100; move it up
```

Selecting only line 5 reports the finding on line 4, since line 5 is part of its anchor. The unused
suppression on line 2 isn't selected, so it isn't reported.
