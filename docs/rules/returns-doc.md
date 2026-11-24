# `returns-doc`

Code: `DOC005`, in the `DOC` set. See the [rule index](README.md) for the codes of all rules.

A documented fn that returns a value must have a `# Returns` section. A fn that returns unit, or a
`Result` whose `Ok` type is unit, needs none.

```rust
/// Decodes output payloads from a successful result with no child submissions.
fn decode_output_payloads(bytes: Vec<u8>) -> anyhow::Result<Vec<Vec<u8>>> {
    let outcome = ExecutionSuccessOutcome::from_wire(bytes)?;
    Ok(TaskOutputsSerializer::deserialize(&outcome.outputs)?)
}
```

```console
$ yscope-linter example.rs
example.rs:1:1: DOC002 errors-doc: fn `decode_output_payloads` returns a `Result` but its docstring has no `# Errors` section; add one
example.rs:1:1: DOC005 returns-doc: fn `decode_output_payloads` returns a value but its docstring has no `# Returns` section; add one
```

The fn returns the decoded payloads on success, so the docstring needs a `# Returns` section, and,
for [`errors-doc`](errors-doc.md), an `# Errors` section:

```rust
/// Decodes output payloads from a successful result with no child submissions.
///
/// # Returns
///
/// The decoded output payloads on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * Forwards [`ExecutionSuccessOutcome::from_wire`]'s return values on failure.
/// * Forwards [`TaskOutputsSerializer::deserialize`]'s return values on failure.
fn decode_output_payloads(bytes: Vec<u8>) -> anyhow::Result<Vec<Vec<u8>>> {
    let outcome = ExecutionSuccessOutcome::from_wire(bytes)?;
    Ok(TaskOutputsSerializer::deserialize(&outcome.outputs)?)
}
```

## Contents

* [Which fns are checked](#which-fns-are-checked)
* [Which return types need a section](#which-return-types-need-a-section)
* [The section](#the-section)
* [Diagnostics](#diagnostics)
* [Known limits and when to suppress](#known-limits-and-when-to-suppress)

## Which fns are checked

These fns are checked when they have a docstring:

* Free fns, including fns nested in other fns.
* Inherent methods, in an `impl Type` block.
* Trait method declarations, with or without a default body.

These are not checked:

* Trait impl methods, in an `impl Trait for Type` block. The trait's declaration documents the
  method.
* A fn without a docstring, or with only blank doc lines. The rule checks the docstrings that exist;
  it doesn't require one.
* Test code, if you pass `--skip-tests` or set `skip-tests = true` in the [`Cargo.toml`
  settings](../../README.md#settings): fns with a `test` attribute such as `#[test]` or
  `#[tokio::test]`, items marked `#[cfg(test)]` with everything inside them, and module files whose
  parent declares them with `#[cfg(test)] mod tests;`. See
  [`errors-doc`](errors-doc.md#which-fns-are-checked) for how such a parent is found.

```rust
/// A store of values.
trait Store {
    /// Loads a value.
    fn load(&self) -> Value;
}

impl Store for MemoryStore {
    /// Loads a value from memory.
    fn load(&self) -> Value {
        todo!()
    }
}

fn decode(bytes: &[u8]) -> Value {
    todo!()
}
```

```console
$ yscope-linter example.rs
example.rs:3:5: DOC005 returns-doc: trait method `load` returns a value but its docstring has no `# Returns` section; add one
```

The rule needs the file's syntax tree. A file that `syn` can't parse gets one `parse-error`
diagnostic that names every skipped rule, and the rule skips the file.

## Which return types need a section

The rule reads the return type as the signature spells it, without type information:

| Return type | Needs `# Returns` |
| ----------- | ----------------- |
| None, `()` or `!` | No |
| A `Result` path whose `Ok` type is `()` or `!`, such as `Result<()>`, `Result<(), E>` or `anyhow::Result<()>` | No |
| A `Result` path without generic arguments, such as an alias `DbResult` | No: its `Ok` type isn't spelled |
| A `Result` path with any other `Ok` type, such as `Result<T>`, `Result<u8, E>` or `io::Result<usize>` | Yes |
| Any other type, such as `Self`, `Option<T>`, `&str`, `(u8, u8)` or `impl Iterator<Item = u8>` | Yes |

* A `Result` path is a path whose last segment ends with `Result`, as in
  [`errors-doc`](errors-doc.md#which-fns-are-checked). Its `Ok` type is its first generic type
  argument. An associated type, such as `Self::ReadyResult`, is a value. So is a struct, enum or
  union, such as `struct WorkloadResult`, that the file declares, or that the file's package
  declares and the file imports from its own crate, such as `use super::infra::WorkloadResult`.
* A return type of `impl Future<Output = R>`, with any further bounds, is classified by `R`. So
  `impl Future<Output = ()>` needs no section, and `impl Future<Output = Result<u8, E>>` needs one.
* An `async fn` is classified by its declared return type: `async fn load() -> u8` needs a section.

```rust
impl Cache {
    /// Clears the cache.
    fn clear(&mut self) -> Result<(), Error> {
        todo!()
    }

    /// Looks up a value.
    async fn get(&self, key: &str) -> Option<Value> {
        todo!()
    }

    /// Flushes the cache.
    fn flush(&self) -> impl Future<Output = io::Result<usize>> + Send {
        async { todo!() }
    }
}
```

```console
$ yscope-linter --rule returns-doc example.rs
example.rs:7:5: DOC005 returns-doc: method `get` returns a value but its docstring has no `# Returns` section; add one
example.rs:12:5: DOC005 returns-doc: method `flush` returns a value but its docstring has no `# Returns` section; add one
```

`clear` returns a `Result` of unit, so it needs no `# Returns` section. With every rule on,
[`errors-doc`](errors-doc.md) reports that `clear` and `flush` have no `# Errors` section.

## The section

* The header is `# Returns`, exactly. A header such as `# Return` doesn't count, so the fn has no
  section.
* The section is selected as the `# Errors` section is in
  [`errors-doc`](errors-doc.md#section-selection): a `Returns` header of a deeper level counts only
  if no header of a smaller level comes before it.
* The section's content isn't checked. The y-scope Rust style guide asks for the returned value,
  with "on success" at the end when the fn returns a `Result`.
* A `# Returns` section on a fn that needs none, such as one that returns `Result<(), E>`, isn't
  reported.

## Diagnostics

Every diagnostic has the code `returns-doc`.

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` I returns a value but its docstring has no `# Returns` section; add one `` | The fn returns a value, and its docstring has no section. Reported at the docstring's first line. | Add the section. |

`I` is the fn, such as ``fn `load` ``, ``method `get` `` or ``trait method `load` ``.

With `--diff` or `FILE:RANGES`, a diagnostic is kept when any line of its fn is selected, from its
first attribute or doc line to its last line. So changing a return type from `()` to a value
reports the missing section.

## Known limits and when to suppress

* Return types are recognized by name only. An alias of a `Result` of unit that doesn't end with
  `Result`, such as `Fallible<()>`, is a value. An alias that ends with `Result` and takes the `Ok`
  type as its first argument is read as a `Result`. A struct or enum whose name ends with `Result`
  and that another package declares, or that a `use .. as` renames, is read as a `Result` whose `Ok`
  type isn't spelled, so it needs no section.
* `Pin<Box<dyn Future<Output = ()>>>` and other futures that aren't an `impl Future` return type are
  values.
* An empty `# Returns` section isn't reported.
* A docstring built only from `#[doc = include_str!(..)]` counts as undocumented.
* Fns generated by macros are not seen.

When the rule is wrong for a fn, suppress it with a reason:

```rust
// yscope-linter: allow(returns-doc): `Fallible` is an alias of `Result<(), Error>`
/// Saves the cache.
fn save(&self) -> Fallible<()> {
    todo!()
}
```

An own-line `allow` above the fn's docstring, or anywhere from its first attribute or doc line
through the fn's first line, covers the finding. `allow-item` above the fn covers it too. See
[Suppression comments](../suppression.md).
