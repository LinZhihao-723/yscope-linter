# `errors-doc`

Code: `DOC002`, in the `DOC` set. See the [rule index](README.md) for the codes of all rules.

The `# Errors` section of a fn's docstring must document every error the fn returns directly and
every function whose errors it forwards, each in its own subsection. It must not document errors the
fn never returns, or functions it never forwards.

The rule reads the fn's body with `syn`. It has no type information, so it decides what an error is
and where it comes from by the shape of the code and the names in it. This page describes those
decisions, so you can tell why a fn is flagged and what the fix is.

```rust
/// Loads the config.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::NotFound`] if `path` is empty.
///
/// ## Forwarded from calls
///
/// * [`read_file`]'s errors.
fn load(path: &str) -> Result<Config, Error> {
    if path.is_empty() {
        return Err(Error::NotFound);
    }
    let text = read_file(path)?;
    parse(&text)
}
```

```console
$ yscope-linter example.rs
example.rs:17:5: DOC002 errors-doc: `load` forwards errors from `parse`, but `Forwarded from calls` has no bullet for it; add "* [`parse`]'s errors."
```

The tail call `parse(&text)` returns `parse`'s errors, so `Forwarded from calls` needs a bullet for
it:

```rust
/// Loads the config.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::NotFound`] if `path` is empty.
///
/// ## Forwarded from calls
///
/// * [`read_file`]'s errors.
/// * [`parse`]'s errors.
fn load(path: &str) -> Result<Config, Error> {
    if path.is_empty() {
        return Err(Error::NotFound);
    }
    let text = read_file(path)?;
    parse(&text)
}
```

> [!IMPORTANT]
> The format is the one of
> [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23).

## Contents

* [Which fns are checked](#which-fns-are-checked)
* [The section format](#the-section-format)
* [Errors returned directly](#errors-returned-directly)
* [Errors forwarded from calls](#errors-forwarded-from-calls)
* [How calls and errors are matched to bullets](#how-calls-and-errors-are-matched-to-bullets)
* [The reverse checks](#the-reverse-checks)
* [Diagnostics](#diagnostics)
* [Migrating](#migrating)
* [Known limits and when to suppress](#known-limits-and-when-to-suppress)

## Which fns are checked

A fn is checked when both of these hold:

* It returns a `Result`: its return type is a path whose last segment ends with `Result`, such as
  `Result<T, E>`, `io::Result<T>`, `anyhow::Result<T>` or `DbResult<T>`. An `async fn` that returns
  such a path counts too.
* Its docstring has an `# Errors` section. See [Section selection](#section-selection).

A fn that returns `impl Future<Output = R>`, where `R` is such a path, is checked too. Its body must
end with an `async` block, which is the part that is read. Without such a block, only the section's
format is checked.

These fns are checked:

* Free fns, and fns nested in other fns. A nested fn is checked on its own.
* Inherent methods and trait impl methods.
* Trait methods with a default body, like any fn.
* Trait method declarations without a body, whose section is a contract. See [Trait method
  declarations](#trait-method-declarations).

A fn of any of these kinds whose return type shows that it can't fail has no errors to document, so
its `# Errors` section is stale: no return type, `()` or `!`, and an `impl Future<Output = ..>` of
one of these, so also an `async fn` without a return type. The section gets one finding at its
header, and nothing in it is read:

```rust
/// Fails the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`update`]'s errors.
pub async fn fail(msg: String) {
    if let Err(e) = update(&msg).await {
        tracing::error!(error = ?e, "failed");
    }
}
```

```console
$ yscope-linter example.rs
example.rs:3:1: DOC002 errors-doc: `fail` returns nothing, so it can't fail; remove its `# Errors` section
```

A fn that returns `!` never returns, so it can't fail either. Describe in prose what such a fn does
with the errors it handles, such as logging them, outside an `# Errors` section.

These fns are not checked:

* A fn without an `# Errors` section. A docstring of a fn that returns a `Result` whose header is
  `# Errors:`, with a colon, gets a finding that asks for `# Errors`.
* A fn whose return type is neither a `Result` path nor one of those above, such as `Option<T>`, an
  alias that doesn't end with `Result` (`Fallible<T>`), an alias of `()`,
  `Pin<Box<dyn Future<..>>>`, an `impl Future` without an `Output`, or `Poll<Result<..>>`. Syntax
  can't tell what these carry.
* Test code, if the rule skips it: with `--skip-tests` or a list that names the rule, such as
  `--skip-tests=errors-doc`, or with `skip-tests = true` or such a list in the [`Cargo.toml`
  settings](../../README.md#settings):
  * A fn with an attribute whose last path segment is `test`, such as `#[test]` or `#[tokio::test]`.
  * Any item marked `#[cfg(test)]` or `#[cfg(all(test, ..))]`, such as a `mod tests` block, and
    everything inside it.
  * A module file whose parent declares it with `#[cfg(test)] mod tests;`. The parent is looked up
    among `mod.rs`, `lib.rs` and `main.rs` in the same directory, and the sibling `<dir>.rs`.
    `#[path]` attributes are not followed.

Test code is checked by default, as any other code is:

```rust
/// Runs a check.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors.
#[test]
fn checks() -> Result<(), Error> {
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: "[`load`]'s errors" names a function whose errors `checks` never forwards
```

With `--skip-tests` or `--skip-tests=errors-doc`, the rule skips `checks`.

The rule needs the file's syntax tree. A file that `syn` can't parse gets a `parse-error`
diagnostic, and the rule skips the file. When the rule skips test code, if a parent file that would
decide whether a file is a test module can't be read or parsed, the file is checked as non-test
code, and a `parse-error` at its first line says why. Each of these diagnostics is reported once per
file, and names every enabled rule it affects:

```text
src/store/tests.rs:1:1: LNT001 parse-error: can't tell whether this file is a `#[cfg(test)]` module: syn failed to parse `src/store/mod.rs` (cannot parse string into token stream); errors-doc, errors-doc-opaque, symbol-order, trait-params-doc, tuple-returns-doc, type-params-doc check it as non-test code
```

### `anyhow` fns

The rule assumes that `anyhow`'s result type is spelled directly, without a type alias. A fn is an
`anyhow` fn when its return type is one of:

* `anyhow::Result<T>`;
* `Result<T, anyhow::Error>`;
* `Result<T>` with a `use` item that imports `anyhow::Result` under its own name, such as
  `use anyhow::Result;` or `use anyhow::{Context, Result};`, at the top of the file or in an inline
  module around the fn. An import in another inline module, such as a `#[cfg(test)] mod tests`,
  doesn't count.

A rename, `use anyhow::Result as R;`, a glob, `use anyhow::*;`, an alias such as
`type Result<T> = anyhow::Result<T>;`, and `Result<T, Error>` with `use anyhow::Error;` aren't
recognized: such a fn is checked as a non-`anyhow` fn. In an `anyhow` fn:

* every error is an `anyhow::Error`, so a head ``[`anyhow::Error`]`` is never stale;
* no bullet takes an `as` clause, under `Returned directly` or `Forwarded from calls`, whatever the
  conversion: `?`, `.into()`, `Into::into`, `From::from`, `anyhow::Error::from`, `anyhow!(..)`,
  `.context(..)`, `.with_context(..)`, or a mapping into another type first, such as
  `.map_err(Error::Io)?`, since the caller sees every error as an `anyhow::Error`. A bullet with an
  `as` clause still documents what it names, and is reported with the bullet without the clause;
* `.context(..)` and `.with_context(..)` on a call forward it, whatever it returns, so the call
  needs its bullet, and an ``[`anyhow::Error`]`` head documents only the errors that the fn builds,
  as [Contexts and `anyhow` fns](#contexts-and-anyhow-fns) describes;
* `From` conversions of the file are never applied: `?` and `.into()` turn every error into
  `anyhow::Error`.

```rust
use anyhow::Context;

/// Runs the job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::Locked`], as [`anyhow::Error`], if the store is locked.
///
/// ## Forwarded from calls
///
/// * [`encode`]'s errors, as [`anyhow::Error`].
/// * [`store`]'s errors, as [`Error::Io`].
fn run(job: &Job) -> anyhow::Result<()> {
    if job.is_locked() {
        return Err(Error::Locked.into());
    }
    let bytes = encode(job).map_err(anyhow::Error::from)?;
    store(&bytes).map_err(Error::Io).context("failed to store")
}
```

```console
$ yscope-linter example.rs
example.rs:9:1: DOC002 errors-doc: `run` is an `anyhow` fn, whose bullets take no `as` clause, but "[`Error::Locked`], as [`anyhow::Error`]" has one; write "* [`Error::Locked`] if ..."
example.rs:13:1: DOC002 errors-doc: `run` is an `anyhow` fn, whose bullets take no `as` clause, but "[`encode`]'s errors, as [`anyhow::Error`]" has one; write "* [`encode`]'s errors."
example.rs:14:1: DOC002 errors-doc: `run` is an `anyhow` fn, whose bullets take no `as` clause, but "[`store`]'s errors, as [`Error::Io`]" has one; write "* [`store`]'s errors."
```

The bullets without their `as` clauses document the fn:

```rust
use anyhow::Context;

/// Runs the job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::Locked`] if the store is locked.
///
/// ## Forwarded from calls
///
/// * [`encode`]'s errors.
/// * [`store`]'s errors.
fn run(job: &Job) -> anyhow::Result<()> {
    if job.is_locked() {
        return Err(Error::Locked.into());
    }
    let bytes = encode(job).map_err(anyhow::Error::from)?;
    store(&bytes).map_err(Error::Io).context("failed to store")
}
```

### Trait method declarations

A trait method without a body documents a contract, not a body. Its section takes exactly one of two
forms, which exclude each other:

* **The declaration documents every error:** only a `Returned directly` subsection, with variant or
  type heads. Its heads aren't compared with any body.
* **The implementations document their errors:** the section is exactly the sentence
  `Implementations document their errors.`, with no subsection.

```rust
trait Store {
    /// Loads a job.
    ///
    /// # Parameters
    ///
    /// * `id` - The job's ID.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`DbError::Sql`] if a DB operation fails.
    /// * [`DbError::JobNotFound`] if no job has the given ID.
    fn load_job(&self, id: JobId) -> Result<Job, DbError>;

    /// Submits a buffer.
    ///
    /// # Parameters
    ///
    /// * `buffer` - The objects to submit.
    ///
    /// # Errors
    ///
    /// Implementations document their errors.
    fn submit(&self, buffer: &[ObjectId]) -> anyhow::Result<()>;
}
```

A section with both, with any other prose, with a bullet outside the subsection, with another
subsection, or with a forwarded call under `Returned directly` is reported. Whether an
implementation's errors match the declaration's contract isn't checked: implementations are usually
in other files.

```rust
trait Store {
    /// Saves a job.
    ///
    /// # Parameters
    ///
    /// * `job` - The job to save.
    ///
    /// # Errors
    ///
    /// Implementations must document their error conditions.
    fn save(&self, job: &Job) -> Result<(), DbError>;

    /// Deletes a job.
    ///
    /// # Parameters
    ///
    /// * `id` - The job's ID.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`sqlx::query`]'s errors.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Store::save`]'s errors.
    fn delete(&self, id: JobId) -> Result<(), DbError>;
}
```

```console
$ yscope-linter example.rs
example.rs:10:5: DOC002 errors-doc: a trait method declaration's `# Errors` section is either only a `## Returned directly` subsection or exactly "Implementations document their errors."
example.rs:23:5: DOC002 errors-doc: a trait method declaration's contract lists errors, not forwarded calls; replace "[`sqlx::query`]'s errors" with the errors it returns
example.rs:25:5: DOC002 errors-doc: a trait method declaration's contract has only a `## Returned directly` subsection; remove `## Forwarded from calls`
```

## The section format

An `# Errors` section has up to three subsections, in this order. A subsection that would be empty
is left out.

```rust
/// Registers a job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::InvalidConfig`] if the configuration has no input paths.
/// * [`Error::PrefixConflict`] if:
///   * the key prefix is a prefix of an existing job's prefix; or
///   * an existing job's prefix is a prefix of it.
///
/// ## Forwarded from calls
///
/// * [`Store::open`]'s errors.
/// * [`Store::insert`]'s errors, as [`Error::Sql`].
///
/// ## Forwarded from values
///
/// * The pending result's errors, when the previous registration failed.
fn register(&self, config: Config) -> Result<JobId, Error> {
    if config.input_paths.is_empty() {
        return Err(Error::InvalidConfig);
    }
    if self.has_prefix_conflict(&config) {
        return Err(Error::PrefixConflict);
    }
    // yscope-linter: allow(errors-doc-opaque): the pending result's errors are documented
    self.pending?;
    let store = Store::open(&self.url)?;
    let id = store.insert(&config).map_err(Error::Sql)?;
    Ok(id)
}
```

### Section selection

* A header is an ATX header outside code fences. The section's header has the title `Errors`.
* The section starts at the `Errors` header of the smallest level, such as `# Errors`.
* If a header of a smaller level comes before it, the `Errors` header belongs to that other section,
  and the fn has no `# Errors` section.
* The section ends at the next header of the same or a smaller level.
* A second `Errors` header of the same level is reported. Merge the two sections.

So an `## Errors` subsection of `# Returns`, which documents the items of a returned stream, is not
the fn's section, and isn't checked. It uses the same subsections one level down, `###`:

```rust
/// Streams the rows.
///
/// # Returns
///
/// A stream of rows.
///
/// ## Errors
///
/// ### Returned directly
///
/// * [`RowError::Corrupted`] if a row is corrupted.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Db::query`]'s errors.
fn rows(db: &Db) -> Result<RowStream, Error> {
    db.query()
}
```

### Subsections

The subsections are the headers one level below the `Errors` header, `##` under `# Errors`, titled
exactly:

| Subsection | Documents |
| --- | --- |
| `Returned directly` | The errors that the fn builds and returns. See [Errors returned directly](#errors-returned-directly). |
| `Forwarded from calls` | The functions whose errors the fn forwards. See [Errors forwarded from calls](#errors-forwarded-from-calls). |
| `Forwarded from values` | The errors in values that the rule can't attribute. See [`Forwarded from values`](#forwarded-from-values). |

These are reported as format findings, and each is read as well as it can be, so that the section's
content is still compared with the body:

* A header with another title. One that differs only in case or by a trailing `:`, such as
  `## Returned Directly:`, is read as that subsection. Any other one, such as `## Notes`, documents
  nothing.
* A subsection header at another level, such as `### Returned directly` under `# Errors`, or
  `# Returned directly` right after the section. It is read as that subsection.
* Subsections out of order, and a second subsection of a kind, whose bullets are read with the
  first's.
* A `Returned directly` or `Forwarded from calls` subsection without a bullet, and a
  `Forwarded from values` subsection without content.
* A bullet before the first subsection, or in a section without subsections, which documents
  nothing.

Prose before the first subsection is allowed and ignored, except in a
[trait method declaration](#trait-method-declarations). Within a subsection, only top-level bullets
are read. Other paragraphs, sub-bullets, deeper headers and link reference definitions are allowed
and ignored.

A section without subsections documents nothing. Its prose is accepted in a fn whose body has no
error source at all, where it states that the fn never fails, for example to satisfy
`clippy::missing_errors_doc`:

```rust
/// Sends a heartbeat.
///
/// # Errors
///
/// This method does not currently return an error.
async fn heartbeat(&self) -> Result<(), Error> {
    self.registry.update().await;
    Ok(())
}
```

If the body can fail, the section gets a finding, and each error the body returns or forwards is
reported as missing.

### `Returned directly` bullets

```text
/// * [`E::V`] if <condition>.
/// * [`E::V`] if:
///   * <condition>; or
///   * <condition>.
/// * [`X::V`], as [`E`], if <condition>.
/// * [`T`] returned from `param` if <condition>.
/// * [`T`] returned from [`path::to::func`], as [`E`], if <condition>.
```

* A bullet starts with a link to the error it documents, its head. One error per bullet: two
  variants with the same condition get two bullets.
* A `returned from` clause after the head, ` returned from ` followed by a parameter in a code span
  or a link to a function, names the callable that builds the error, when the rule can't read its
  body. See [Builders the rule can't read](#builders-the-rule-cant-read). An `as` clause follows the
  callable.
* An `as` clause, `, as ` followed by one link, names the one target that the error is explicitly
  converted or mapped into. See [Conversions](#conversions) and [The `as` clause](#the-as-clause).
  An error mapped into more than one target takes none, and an [`anyhow` fn](#anyhow-fns)'s bullets
  take none.
* What follows the head, the `returned from` clause or the `as` clause is free text, which isn't
  read: ` if ..`, ` when ..`, ` for any other error.`, or `:` with condition sub-bullets. The links
  in it document nothing. Free text right after the head that starts with `, as [` is read as an
  `as` clause, so name targets there in other words, such as ``, mapped into [`E::A`] or [`E::B`]``.
  `returned from` right after the head is reserved for the clause, so free text can't start with
  it: ``[`Error::Empty`] returned from the cache`` names no callable and is reported, while
  ``[`Error::Empty`] if the cache returns no value`` is free text.

A link is any of these:

* `` [`path`] ``, an intra-doc link.
* `` [`path`](target) `` and `` [`path`][label] ``, which name the code text `path`.
* `[text](path)`, which names the target.
* `[text][label]` and `[text]`, which name the target of the label's definition. The definition may
  be anywhere in the docstring, such as at its end.

```rust
/// Opens a session.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::Closed`] if the session is closed.
/// * [`Error::Denied`] if:
///   * the user is unknown; or
///   * the user is banned.
/// * [the timeout error](Error::Timeout) if the server doesn't answer.
/// * [the overload error][overloaded] if the server is busy.
///
/// [overloaded]: Error::Overloaded
fn open(session: &Session) -> Result<(), Error> {
    if session.is_closed() {
        return Err(Error::Closed);
    }
    if session.user().is_none() {
        return Err(Error::Denied);
    }
    if session.is_busy() {
        return Err(Error::Overloaded);
    }
    Err(Error::Timeout)
}
```

### `Forwarded from calls` bullets

```text
/// * [`f`]'s errors.
/// * `callback`'s errors.
/// * [`f`]'s errors, as [`E::V`].
/// * [`f`]'s errors, except [`E::NotFound`], which it handles.
```

* A bullet starts with a link to the function, or a code span that names a parameter of the fn,
  which can't be linked, followed by `'s errors`. A macro is named with its `!`, such as
  ``[`write!`]'s errors``, and a link to `write` doesn't name the macro `write!`, nor the other way
  round. One function per bullet. A code span that names
  no parameter is reported, and is told to link the function.
* The link spells the function as the file's `use` items resolve it, with a qualifier for a method
  call, such as ``[`Store::insert`]`` for `self.store.insert(..)`, as [How calls and errors are
  matched to bullets](#how-calls-and-errors-are-matched-to-bullets) describes.
* An `as` clause, `, as ` followed by one link, names the one target that the function's errors are
  mapped into. It is required when every forward of the function is mapped explicitly the same way
  into one target, and rejected otherwise: for an unmapped forward, for a function whose errors
  leave the fn in more than one way, including a mapping with more than one target, and in an
  [`anyhow` fn](#anyhow-fns). See [The `as` clause](#the-as-clause).
* Then the bullet ends, with or without a `.`, or continues with free text after a comma, which
  isn't read, such as `, except ..`, `, when ..`, `, mapped into ..` or `, if:` with sub-bullets.
  Free text that starts with `, as [` is read as an `as` clause.
* Bullets without `as` come first, then bullets with `as`.
* One bullet per function: a second bullet for a function, spelled the same or another way that
  the file's `use` items resolve to the same path, is reported whatever its `as` clause.

```rust
/// Submits a job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`validate`]'s errors.
/// * [`Store::insert`]'s errors.
/// * [`notify`]'s errors, except [`Error::Muted`], which it ignores.
/// * [`audit`]'s errors, if:
///   * auditing is enabled.
/// * [`Job::create`]'s errors, as [`Error::BadRequest`].
fn submit(&self, request: Request) -> Result<(), Error> {
    validate(&request)?;
    let job = Job::create(request).map_err(|_| Error::BadRequest)?;
    self.store.insert(&job)?;
    notify(&job)?;
    audit(&job)
}
```

### `Forwarded from values`

This subsection documents the errors of [opaque sites](#opaque-sites): values whose source the rule
can't name, such as `res?` on a variable. Its bullets can't be matched to sites without types, so
`errors-doc` doesn't read them: any content is accepted, and a reviewer checks it. The sites
themselves are reported by [`errors-doc-opaque`](errors-doc-opaque.md) until a statement-level
`allow` confirms them.

```text
/// * <what the value is>'s errors[, as [`E::V`]][, <when>].
```

Whether the subsection must be present is checked by `errors-doc-opaque`: a fn needs it exactly
when it has a confirmed site at its own depth, as [`Forwarded from
values`](errors-doc-opaque.md#forwarded-from-values) describes. `errors-doc` names it only as the
fix that the no-subsection finding suggests for a section without subsections of a fn whose only
error sources are opaque sites at its own depth, and as the place where a stale bullet beside such
a site may move.

## Errors returned directly

An error is returned directly when the body builds it and returns it. Each one needs a bullet under
`Returned directly`, and each bullet there must name an error that the body builds.

### Return positions

An `Err(..)` counts only where its value leaves the fn:

* The fn's tail expression, a `return` value, or the operand of `?`.
* Inside any of these: a block's tail, an `if` or `else` branch, a `match` arm, and a `select!` arm.
* An argument that a value method may return, such as the `Err(..)` of `.map_or(Err(..), ..)`.
* The value and the `return` values of a closure that runs in place, such as the closure of
  `std::thread::scope(..)`, when the call is in a return position. See [Closures, async blocks and
  nested items](#closures-async-blocks-and-nested-items).
* The value and the `return` values of a closure bound with `let` and called by name in a return
  position, such as the `inner` of `inner(1)?`. See [Closures called by
  name](#closures-called-by-name).
* The value and the `return` values of a closure or an async block passed to a call in a return
  position, and of what a traced spawned task runs. See [Closures passed to a
  call](#closures-passed-to-a-call) and [Spawned tasks](#spawned-tasks).

An `Err(..)` passed to a function, compared, asserted or matched against is not returned:

```rust
/// Cancels the pending requests.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::clear`]'s errors.
fn cancel(&self, tx: Sender<Result<(), Error>>) -> Result<(), Error> {
    tx.send(Err(Error::Cancelled));
    self.results.push(Err(Error::Timeout));
    match self.state() {
        Err(Error::Closed) => {}
        _ => {}
    }
    self.store.clear()
}
```

### What builds an error

These build a directly returned error:

* `Err(Error::Variant)`, `Err(Error::Variant(..))` and `Err(Error::Variant { .. })`.
* `.ok_or(Error::Variant)` and `.ok_or_else(|| Error::Variant)`. The receiver is an `Option`, so
  nothing is forwarded.
* A constructor call `Type::ctor(..)` of a constructor fn that the file declares, such as
  `Status::internal(..)` beside an `impl Status` of the file that declares `internal`. A head
  `Type`, `Type::Ctor` or `Type::ctor` documents it. A constructor fn of another file, such as
  `syn::Error::new_spanned(..)`, is a [builder the rule can't read](#builders-the-rule-cant-read).
* A call of a callable parameter of the fn, or of a fn of another file, which is a [builder the rule
  can't read](#builders-the-rule-cant-read) too.
* A conversion of one of these with `.map_err(..)`, such as
  `Err(Error::Variant).map_err(Into::into)?`, which returns the variant as `Err(Error::Variant)?`
  does.
* The anyhow macros `bail!`, `ensure!`, and `anyhow!` or `format_err!` inside `Err(..)`. A head
  `anyhow::Error` documents them, in one bullet with condition sub-bullets or in one bullet per
  condition.
* A call of a closure bound with `let` whose value builds one of these, such as `internal(..)` after
  `let internal = |reason| Err(Error::Internal { reason });`.
* A call of an error factory, which builds its error as the expression written in place does. An
  error factory is a closure bound with `let`, of any arity, whose value is one of these without the
  `Err(..)`, such as `too_large()` after `let too_large = || Error::TooLarge { max };`, or the path
  of a type's constructor fn bound with `let`, such as `to_decode_error(..)` after
  `let to_decode_error = DecodeError::new;`, which builds what `|e| DecodeError::new(e)` builds. Its
  call counts in `Err(..)`, `.ok_or(..)` and `.ok_or_else(|| ..)`, and bound with `let` and returned
  later, as in `let error = too_large(); .. return Err(error);`, and so does the factory named in
  `.ok_or_else(too_large)`.
* A name that a `let` of a `match` arm, an `if let` branch or a closure's body binds to one of
  these, also when the arm's pattern or the closure's parameter binds the same name, such as
  `Some(e) => { let e = Error::Missing; Err(e) }`.
* An operator expression that `Err(..)` returns from the fn without `?`, in `return Err(<expr>)` or
  a tail `Err(<expr>)`: a binary one, such as `total - limit`, or `-x` or `!x` of anything but a
  literal, also through a `let` binding without `mut`, as in
  `let total = a + b; return Err(total);`. No conversion follows, so the compiler fixes the value's
  type to the fn's error type, and a head that names that type documents it, as one does for
  `Err(reserved.add(usage))`. At a `?`, under a conversion such as `Err(total.into())`, and in a
  closure or an async block that isn't the fn's own, such as one passed to a call or run by a task,
  the value stays an [opaque site](#opaque-sites).

The head of an error built in any of these forms is the outermost constructor written: the variant,
the type of a constructor call or the struct of a struct literal. Its arguments and fields are never
read as errors, as for the [targets of a mapper](#the-as-clause). So
`Err(WireError::Overflow(String::new()))` is documented by ``[`WireError::Overflow`]``,
`Err(Outer::V(Inner::X))` by ``[`Outer::V`]`` and `Err(A::V(B::W(C::X)))` by ``[`A::V`]``, not by an
inner value with an `as` clause, which is reported, nor by a bare inner value, which is [reported as
data](#stale-returned-directly-bullets) of the error. The free text after the head may name the
inner value, as in ``* [`Outer::V`] if the state is missing, with [`Inner::X`] as its cause.``, and
isn't checked, and several bullets may share a head.

```rust
/// Appends a payload part.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`String`], as [`WireError::Overflow`], if the part is too long.
pub fn append(n: usize) -> Result<u32, WireError> {
    if n > u32::MAX as usize {
        return Err(WireError::Overflow(String::new()));
    }
    Ok(0)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `append` returns [`WireError::Overflow`] directly without converting it, but its bullet names [`String`] and says ", as [`WireError::Overflow`]"; name the error by its outermost constructor, as "* [`WireError::Overflow`] if ..."
```

``* [`WireError::Overflow`] if the part is longer than `u32::MAX` bytes.`` documents it.

A literal or a message built in place, such as `Err(())`, `Err(false)`, `.ok_or(())`,
`.ok_or_else(|| 0)` or `Err(format!(..))`, builds no error to name, so it needs no bullet.

```rust
/// Looks up a user.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::EmptyName`] if `name` is empty.
fn find(&self, name: &str, id: u64) -> Result<User, Error> {
    if name.is_empty() {
        return Err(Error::EmptyName);
    }
    let user = self.cache.get(id).ok_or(Error::NotCached)?;
    let _ = self.users.get(name).ok_or_else(|| Error::UnknownUser { name: name.to_owned() })?;
    if user.is_banned() {
        Err(Error::Banned(id))
    } else {
        Ok(user)
    }
}
```

```console
$ yscope-linter example.rs
example.rs:12:35: DOC002 errors-doc: `find` returns [`Error::NotCached`] directly, but `Returned directly` has no bullet for it; add "* [`Error::NotCached`] if ..."
example.rs:13:34: DOC002 errors-doc: `find` returns [`Error::UnknownUser`] directly, but `Returned directly` has no bullet for it; add "* [`Error::UnknownUser`] if ..."
example.rs:15:9: DOC002 errors-doc: `find` returns [`Error::Banned`] directly, but `Returned directly` has no bullet for it; add "* [`Error::Banned`] if ..."
```

```rust
/// Starts the server.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if:
///   * `port` is 0; or
///   * `host` is empty.
///
/// ## Forwarded from calls
///
/// * [`bind`]'s errors.
fn start(host: &str, port: u16) -> anyhow::Result<()> {
    if port == 0 {
        anyhow::bail!("port 0 is not allowed");
    }
    anyhow::ensure!(!host.is_empty(), "the host is empty");
    bind(host, port)?;
    Ok(())
}
```

An error factory's parameters hide the fn's bindings of the same names in its body, so
`|e| Error::Wrap(e)` after `let e = Error::A;` builds `Error::Wrap` alone. A later `let`, an
assignment, a pattern or a closure parameter of the factory's name hides the factory, except as
[Known limits](#known-limits-and-when-to-suppress) describes. A closure whose value is a parameter,
a literal, or a call of a fn or a method that isn't a constructor call `Type::ctor(..)`, such as
`|| self.invalid(..)` or `|| invalid(..)`, isn't a factory, and its call is a helper's, as
[Helpers](#helpers) describes. A factory whose value is a conversion, such as
`|| Error::TooLarge.into()` or `|| Outer::from(Error::TooLarge)`, converts its error in `Err(..)` as
the conversion written in place does, as [Conversions](#conversions) describes. A factory that maps
a call's error, as in `.map_err(|_| too_large())`, or a one-parameter factory named in
`.map_err(..)`, such as `.map_err(wrap)` after `let wrap = |e| Error::Wrap(e);` or
`.map_err(to_decode_error)` after `let to_decode_error = DecodeError::new;`, maps it with an `as`
clause, as [The `as` clause](#the-as-clause) describes.

```rust
/// Checks the decompressed size.
///
/// # Returns
///
/// The doubled size on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`JobSubmissionError::Io`] if reading fails.
fn check_size(size: u64, max_decompressed_size: u64) -> Result<u64, JobSubmissionError> {
    let too_large = || JobSubmissionError::DecompressedTooLarge {
        max_size: max_decompressed_size,
    };
    if size > max_decompressed_size {
        return Err(too_large());
    }
    let doubled = size.checked_mul(2).ok_or_else(|| too_large())?;
    Ok(doubled)
}

/// Doubles the decompressed size.
///
/// # Returns
///
/// The doubled size on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`JobSubmissionError::DecompressedTooLarge`] if the doubled size overflows.
fn double_size(size: u64, max_decompressed_size: u64) -> Result<u64, JobSubmissionError> {
    let too_large = || JobSubmissionError::DecompressedTooLarge {
        max_size: max_decompressed_size,
    };
    let doubled = size.checked_mul(2).ok_or_else(too_large)?;
    Ok(doubled)
}
```

```console
$ yscope-linter example.rs
example.rs:11:1: DOC002 errors-doc: [`JobSubmissionError::Io`] is documented under `Returned directly`, but `check_size` never returns it directly; remove the bullet, or document the call that returns it under `Forwarded from calls`
example.rs:17:16: DOC002 errors-doc: `check_size` returns [`JobSubmissionError::DecompressedTooLarge`] directly, but `Returned directly` has no bullet for it; add "* [`JobSubmissionError::DecompressedTooLarge`] if ..."
```

The fix is ``* [`JobSubmissionError::DecompressedTooLarge`] if ..`` in place of the `Io` bullet of
`check_size`. `double_size` is clean: the factory named in `.ok_or_else(too_large)` builds its error
as `.ok_or_else(|| too_large())` does.

A constructor fn bound with `let` builds and maps as its closure form does, so the path form that
clippy's `redundant_closure` asks for lints the same:

```rust
/// Decodes the wire value.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`decode`]'s errors, as [`OtherError`].
fn from_wire(wire: &Wire) -> Result<Outcome, DecodeError> {
    let to_decode_error = DecodeError::new;
    if wire.is_empty() {
        return Err(to_decode_error("empty"));
    }
    decode(wire).map_err(to_decode_error)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `from_wire` maps errors from `decode` into [`DecodeError`], but its bullet says ", as [`OtherError`]"; write "* [`decode`]'s errors, as [`DecodeError`]."
example.rs:11:16: DOC002 errors-doc: `from_wire` returns [`DecodeError`] directly, but `Returned directly` has no bullet for it; add "* [`DecodeError`] if ..."
```

An operator expression returned in `Err(..)` builds the fn's own error type, so its head names that
type:

```rust
/// Reserves the usage.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`check`]'s errors.
fn reserve(reserved: Usage, usage: Usage, limit: Usage) -> Result<(), Usage> {
    check(usage)?;
    let total = reserved + usage;
    if total > limit {
        return Err(total - limit);
    }
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:12:16: DOC002 errors-doc: `reserve` returns [`Usage`] directly, but `Returned directly` has no bullet for it; add "* [`Usage`] if ..."
```

### Conversions

An error converted on its way out is documented in the converted form, ``[`X::V`], as [`E`]``:

* An explicit conversion, such as `Err(DbError::Corrupted.into())`, `Err(Error::from(x))` or
  `Err(Box::new(x))`, converts into the fn's own error type `E`. The `as` clause names `E`, or one
  variant of `E`, which a `From` impl in another file may build. A conversion of an error of type
  `E` already, such as `Err(Error::A.into())`, converts nothing and takes no `as`.
* A conversion into a type that the rule can't name, because the fn's error type isn't a plain
  path, such as `DbResult<T>`, still needs an `as` clause with a link, whose target isn't checked.
* Wrapping in a variant converts nothing, so it takes no `as`: `Err(Outer::V(Inner::X))` is
  documented by ``[`Outer::V`]``, as [What builds an error](#what-builds-an-error) describes. An
  `as` clause is only for an explicit conversion, `.into()`, `Into::into`, `From::from`,
  `Box::new` or anyhow, of the outermost constructor, and the rule doesn't follow a conversion into
  its arguments. So `Err(CacheError::Internal(x).into())` in a fn that returns
  `StorageServerError` is documented by ``[`CacheError::Internal`], as [`StorageServerError`]``, or
  with a variant of `StorageServerError` as the target, and with a `#[from]` conversion of the same
  file by ``[`StorageServerError::Cache`]``, without `as`.
* An implicit conversion through `?`, such as `Err(DbError::Corrupted)?`, takes no `as`: the rule
  can't check it.
* When the same file declares the conversion, with a `#[from]` field or an `impl From<S> for T`
  whose `from` builds variants of `T`, the converted variant documents the error, without `as`. The
  error it is converted from documents it too, also without `as`, and a bullet with an `as` clause
  is told to name the converted variant. In an [`anyhow` fn](#anyhow-fns), the file's conversions
  are never applied.
* In an [`anyhow` fn](#anyhow-fns), no conversion takes an `as` clause.
* An error that a [builder the rule can't read](#builders-the-rule-cant-read) builds is documented
  by its type before the conversion, with its `as` clause after the `returned from` clause, such as
  ``[`Inner`] returned from `too_large`, as [`Error`]`` for `Err(too_large().into())`. The file's
  conversions don't respell it, so a `#[from]` variant doesn't document it.

```rust
/// Loads the state.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`DbError::Corrupted`] if the DB state is corrupted.
/// * [`Error::Locked`], as [`Error`], if another process holds the DB.
/// * [`Inner::Missing`], as [`Outer::State`], if the state is missing.
fn load_state(db: &Db) -> Result<State, Error> {
    if db.is_corrupted() {
        return Err(DbError::Corrupted.into());
    }
    if db.is_locked() {
        return Err(Error::Locked);
    }
    if db.is_empty() {
        return Err(Outer::State(Inner::Missing));
    }
    Ok(State)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `load_state` returns [`DbError::Corrupted`] directly, converted into [`Error`], but its bullet has no `as` clause; write "* [`DbError::Corrupted`], as [`Error`], if ..."
example.rs:8:1: DOC002 errors-doc: `load_state` returns [`Error::Locked`] directly without converting it, but its bullet says ", as [`Error`]"; write "* [`Error::Locked`] if ..."
example.rs:9:1: DOC002 errors-doc: `load_state` returns [`Outer::State`] directly without converting it, but its bullet names [`Inner::Missing`] and says ", as [`Outer::State`]"; name the error by its outermost constructor, as "* [`Outer::State`] if ..."
```

These bullets document the three errors:

```rust
/// Loads the state.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`DbError::Corrupted`], as [`Error::Db`], if the DB state is corrupted.
/// * [`Error::Locked`] if another process holds the DB.
/// * [`Outer::State`] if the state is missing.
fn load_state(db: &Db) -> Result<State, Error> {
    if db.is_corrupted() {
        return Err(DbError::Corrupted.into());
    }
    if db.is_locked() {
        return Err(Error::Locked);
    }
    if db.is_empty() {
        return Err(Outer::State(Inner::Missing));
    }
    Ok(State)
}
```

With the conversion in the same file, the converted variant documents it:

```rust
enum Error {
    Db(#[from] DbError),
}

/// Loads the state.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::Db`] if the DB state is corrupted.
fn load_state(db: &Db) -> Result<State, Error> {
    if db.is_corrupted() {
        return Err(DbError::Corrupted.into());
    }
    Ok(State)
}
```

### Helpers

A call to a helper fn of the same file inside `Err(..)`, such as `Err(transport_error(..))`, is
resolved one level deep when it is an error-building helper:

* **Location:** it is a free fn of the same file in scope for an unqualified name, as described
  below, or an inherent fn of the fn's own type called as `Self::name(..)` or by the type's own
  name, such as `Lexer::name(..)` inside `impl Lexer`. A `let` closure, a trait method, a trait impl
  method and a method called as `self.name(..)` aren't. A `let` closure whose value is an error is
  an [error factory](#what-builds-an-error) instead.
* **Signature:** it isn't `async` or generic over a constant, and returns a type path that names no
  type parameter, not a `Result`, an `Option`, a `Box`, a reference or `impl Trait`.
* **Body:** each of its tail and `return` values, through blocks, `if` and `match`, is an error it
  builds, as [What builds an error](#what-builds-an-error) lists.

Each error it builds needs a bullet under `Returned directly`. The helper returns an error, not a
`Result`, so it can't fail, and a bullet for it under `Forwarded from calls` documents nothing:

```rust
fn transport_error(message: &str) -> Error {
    Error::Transport(message.to_owned())
}

/// Sends a message.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Channel::write`]'s errors.
/// * [`transport_error`]'s errors.
fn send(channel: &Channel, message: &str) -> Result<(), Error> {
    if channel.is_closed() {
        return Err(transport_error("closed"));
    }
    channel.write(message)
}
```

```console
$ yscope-linter example.rs
example.rs:12:1: DOC002 errors-doc: "[`transport_error`]'s errors" names a function whose errors `send` never forwards
example.rs:15:16: DOC002 errors-doc: `send` returns [`Error::Transport`] directly, but `Returned directly` has no bullet for it; add "* [`Error::Transport`] if ..."
```

The fix is ``* [`Error::Transport`] if the channel is closed.`` under `Returned directly`, in place
of the `transport_error` bullet.

A fn of another file, whose body the rule can't read, is a [builder the rule can't
read](#builders-the-rule-cant-read), which a bullet names. Any other helper of the file makes only
the type of its error known, such as an `async` one, a `self.` method or one whose body calls
another helper. So does a method of a variable bound to a call, of a parameter or of a field of
`self` that isn't a conversion, an error adaptor or a value method, such as
`Err(reader.corrupt(..))` or `.ok_or_else(|| reader.corrupt(..))`, which the rule treats as a helper
too. A helper in `.ok_or(helper(..))`, `.ok_or_else(|| helper(..))` and a block-bodied
`.ok_or_else(|| { ..; helper(..) })` is resolved the same way, and so is one whose error the fn
binds with `let` and returns later, such as the `error` of
`let error = self.error_here(..); .. return Err(error);`. The error still needs a bullet:

* When the helper fns of the file agree on a return type, a head that names the type or one of its
  variants documents the error.
* Otherwise, any head under `Returned directly` documents it.

```rust
fn transport_error(message: &str) -> Error {
    errors::build(message)
}

/// Sends a message.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Channel::write`]'s errors.
fn send(channel: &Channel, message: &str) -> Result<(), Error> {
    if channel.is_closed() {
        return Err(transport_error("closed"));
    }
    channel.write(message)
}
```

```console
$ yscope-linter example.rs
example.rs:14:16: DOC002 errors-doc: `send` returns the [`Error`] that `transport_error` builds, but `Returned directly` has no bullet for it; add a bullet for the variant `transport_error` builds, or "* [`Error`] if ..."
```

An unqualified name, such as the `transport_error` of `transport_error(..)` or the `wrap` of
`.map_err(wrap)`, names a free fn of the file only when it is in scope:

* The fn is declared in the inline module of the calling fn, or else in the nearest inline module
  around it that declares a fn of that name. A fn of a nested module, such as one in a
  `#[cfg(test)] mod tests`, is out of scope.
* No parameter of the fn and no local binding in effect at the name has that name. A `let`, a `for`
  pattern, a `match` arm's pattern, an `if let` or `while let` pattern and a closure's parameter
  shadow the fn from their binding until their block, loop, arm or closure ends, so the initializer
  of `let wrap = wrap(e);` still names the fn.

Any other unqualified name is resolved as one that the file doesn't declare, such as a mapper that
the rule can't resolve:

```rust
fn wrap(error: io::Error) -> Error {
    Error::Wrapped(error)
}

/// Loads with each of the source's mappers.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors.
fn load_mapped(source: &Source) -> Result<(), Error> {
    for wrap in source.mappers() {
        load().map_err(wrap)?;
    }
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:11:1: DOC002 errors-doc: `load_mapped` maps errors from `load` with `wrap`, which `errors-doc` can't resolve, but its bullet has no `as` clause; write "* [`load`]'s errors, as [..].", naming what the errors become in place of `[..]`
```

### Builders the rule can't read

When the body returns an error that a callable builds, the bullet names the error that the callable
builds if the rule can read the callable's body: a [helper](#helpers) or a constructor fn of the
file, or a `let` closure such as an [error factory](#what-builds-an-error). Otherwise, the bullet
names the callable in a `returned from` clause, ``* [`T`] returned from <callable> if ..``, since
the error it builds can't be named, and the rule checks the clause. Such a builder is:

* A callable parameter of the fn that no local binding shadows, such as the `not_found` of
  `not_found: impl FnOnce() -> Error`. The clause names it in a code span, `` `not_found` ``, as a
  [`Forwarded from calls` bullet](#forwarded-from-calls-bullets) does.
* A fn or an associated fn that the file doesn't declare, such as `errors::not_found(..)`,
  `ExecutorError::incompatible_version(..)` of a type declared in another file, or
  `std::io::Error::other(..)`. The clause links it, as ``[`errors::not_found`]``, and the link is
  matched as a call bullet's is, through the file's `use` items, as [Calls](#calls) describes.

The file declares a fn by how the call spells it, not by its type:

* A one-segment name, when a free fn of that name is in scope, as [Helpers](#helpers) describes.
* `Self::f`, or `T::f` for an upper camel case `T`, when an `impl` or a trait of the file for the
  fn's own type, or for `T`, declares `f`.
* `module::f`, when the file has a free fn `f`, in any inline module.

The head is a type, which the bullet may also name by one of its variants:

* Where the error leaves the fn itself without a conversion, in `return Err(..)`, a tail
  `Err(..)` or `.ok_or_else(..)`, or an `Err` arm, the compiler fixes its type to the fn's error
  type, so the head names that type.
* At a `?`, under `.into()` or another explicit conversion, and in a closure or an async block that
  isn't the fn's own, such as one passed to a call or run by a task, the head of a callable
  parameter's error names the type that its bound declares, such as `Inner` for
  `impl FnOnce(u32) -> Inner`, and the head of another builder's error isn't checked.

The rule applies wherever such a callable builds the error: `Err(f(..))`, `.ok_or(f(..))`,
`.ok_or_else(f)`, `.ok_or_else(&f)`, `.ok_or_else(|| f(..))`, an `Err` arm, and a name bound with
`let` to `f(..)` and returned later, as in `let error = errors::too_large(9); .. Err(error)`. An
explicit conversion takes an `as` clause after the callable, as [Conversions](#conversions)
describes. A builder called only in a closure or an async block that isn't the fn's own, such as a
task's, needs no bullet, and a bullet for it isn't stale.

```rust
/// Waits.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Other::Mongo`] if the job doesn't exist.
///
/// ## Forwarded from calls
///
/// * `read`'s errors.
pub fn wait2(
    read: impl FnOnce() -> Result<Option<u32>, Error>,
    not_found: impl FnOnce() -> Error,
) -> Result<u32, Error> {
    let Some(v) = read()? else {
        return Err(not_found());
    };
    Ok(v)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: [`Other::Mongo`] is documented under `Returned directly`, but `wait2` never returns it directly; remove the bullet, or document the call that returns it under `Forwarded from calls`
example.rs:17:16: DOC002 errors-doc: `wait2` returns the error that `not_found` builds, but `Returned directly` has no bullet for it; add "* [`Error`] returned from `not_found` if ..."
```

``* [`Error`] returned from `not_found` if the job doesn't exist.`` documents it: the caller decides
which error `not_found` builds, and the compiler fixes its type to `Error`. Under a conversion, the
head is the parameter's declared output type:

```rust
/// Finds a value.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error`] returned from `not_found` if the value is missing.
/// * [`Inner`] returned from `too_large` if the value is too large.
pub fn find(
    id: u32,
    not_found: impl FnOnce(u32) -> Inner,
    too_large: impl FnOnce() -> Inner,
) -> Result<u32, Error> {
    let v = lookup(id).ok_or_else(|| not_found(id))?;
    if v > 9 {
        return Err(too_large().into());
    }
    Ok(v)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `find` returns the error that `not_found` builds, of type [`Inner`], but its bullet names [`Error`]; write "* [`Inner`] returned from `not_found` if ..."
example.rs:8:1: DOC002 errors-doc: `find` returns the error that `too_large` builds, converted into [`Error`], but its bullet has no `as` clause; write "* [`Inner`] returned from `too_large`, as [`Error`], if ..."
```

A bullet without the clause, whose head may name the error, is reported with the clause to add,
and one bullet stands for one builder. A builder of another file whose error's type is unknown is
suggested with the type of a constructor fn `Type::ctor`, or with a placeholder:

```rust
use crate::errors;

/// Finds a value.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ExecutorError`] if `id` is zero.
/// * [`ExecutorError::IncompatibleVersion`] if `id` is one.
pub fn find(id: u32) -> Result<u32, ExecutorError> {
    if id == 0 {
        return Err(errors::not_found(id));
    }
    if id == 1 {
        return Err(ExecutorError::incompatible_version(id, 2));
    }
    let v = lookup(id).ok_or_else(|| errors::missing(id))?;
    Ok(v)
}
```

```console
$ yscope-linter example.rs
example.rs:9:1: DOC002 errors-doc: `find` returns the error that `errors::not_found` builds, but its bullet has no `returned from` clause; write "* [`ExecutorError`] returned from [`errors::not_found`] if ..."
example.rs:10:1: DOC002 errors-doc: `find` returns the error that `ExecutorError::incompatible_version` builds, but its bullet has no `returned from` clause; write "* [`ExecutorError`] returned from [`ExecutorError::incompatible_version`] if ..."
example.rs:18:24: DOC002 errors-doc: `find` returns the error that `errors::missing` builds, but `Returned directly` has no bullet for it; add "* [`<type>`] returned from [`errors::missing`] if ...", with the type that `errors::missing` returns in place of `<type>`
```

A same-file fn, a `let` closure, a method such as `reader.corrupt(..)` or `self.invalid(..)`, a
`T::new()` of a type parameter `T`, and a constructor fn bound with `let`, such as `to_decode_error`
after `let to_decode_error = DecodeError::new;`, take no clause: a bullet names the error they
build, or its type, as [Helpers](#helpers) and [What builds an error](#what-builds-an-error)
describe. A `returned from` clause for one of them is [stale](#stale-returned-directly-bullets).
So is one for a callable that builds no error the fn returns. A callable passed to `.map_err(..)`,
such as the `Status::internal` of `.map_err(|e| Status::internal(e.to_string()))`, maps a call's
error, which the call's bullet documents with an `as` clause.

## Errors forwarded from calls

An error is forwarded when the body returns the error of a call, unchanged or mapped. Each
forwarded function needs a bullet under `Forwarded from calls`, with an `as` clause for an explicit
mapping, and each bullet there must name a function whose errors the body forwards.

### What forwards

* `call()?` and `call().await?`, for fn calls and method calls.
* A call in a return position: the tail expression, or `return call()`.
* A binding of a call that is returned later: `let result = call(); result?`, or a tail `result`.
  `.map_err(..)`, `.context(..)`, `.with_context(..)` and the methods below that keep the receiver's
  error are peeled first, so `let result = call().context(..); result?` forwards `call`, mapped as
  the adaptor maps it, which [The `as` clause](#the-as-clause) describes. So does an adaptor at the
  use, as in `let result = call(); result.map_err(Error::Io)?`. A type
  annotation, as in `let result: Result<u8, Error> = call();`, and an alias of such a binding, as in
  `let other = result;`, bind the call too, unless the call is a sink such as `.collect()`, whose
  errors come from its items.
* A binding of a call that a `let` inside a block makes, when the block's value is the binding,
  such as `{ let result = call(); result }?`, also in a `match` arm, an `if` branch or a closure's
  body, and also when the arm's pattern or the closure's parameter binds the same name.
* A call of a closure bound with `let`, by its name, in a return position, which runs the closure
  there, so the calls and errors of its body leave the fn, as [Closures called by
  name](#closures-called-by-name) describes. The closure's own adaptors map its calls, so
  `let create = |d| create_dir_all(d).context(".."); create(a)?` forwards `create_dir_all` in an
  anyhow context, which outside an `anyhow` fn needs
  ``[`create_dir_all`]'s errors, as [`anyhow::Error`].``. Under `.map_err(..)`, `.context(..)` or
  `.with_context(..)` at the call, and through a binding that a `match` or an `if let` passes on,
  such as `let r = inner(1); match r { Err(e) => return Err(e), .. }`, the call forwards only the
  call in the closure's value, after the same peeling, mapped by the adaptor at the call, so
  `create(a).map_err(Error::Io)?` needs ``[`create_dir_all`]'s errors, as [`Error::Io`].``.
* Not a call of a `let` binding of a fn path, such as `fetch(self, a)` after
  `let fetch = Self::load;`. The rule doesn't follow the binding, and reports each such call
  instead, as [Closures called by name](#closures-called-by-name) describes. A binding of a type's
  constructor fn, such as `let fetch = Store::load;`, is followed, so `fetch(id)?` forwards
  `Store::load`.
* A `match` arm or an `if let` that passes the error on, as the `match` on `self.start(..)` below
  does, also when the `match` or the `if let` is on a binding of a call, such as `match &result`
  after `let result = call();`, also under an error adaptor, such as
  `match result.map_err(Error::Io) { .. }`, which maps the call's error as [The `as`
  clause](#the-as-clause) describes. So do `Err(e @ Error::A(..))`, a guarded arm
  `Err(e) if c => ..`, `Err(e.clone())` and `Err(e)?`. `Err(e.into())`, `Err(X::from(e))`,
  `Err(E::V(e))`, `Err(e.context(..))`, `Err(e).with_context(..)` and `Err(e).map_err(f)` map the
  call's error as [The `as` clause](#the-as-clause) describes. Any other method of the error, such
  as `Err(e.in_archive(..))`, maps the call's error with a mapper the rule can't resolve. The arm's
  `Err(e)` forwards the call anywhere in the arm, also from a nested `if` or `else` branch or an
  inner `match` arm, such as `Err(e) => if eof { Err(e) } else { Ok(0) }` or
  `Err(e) => match e.hint { None => Err(e), .. }`.
* The error of a `let Err(e) = call() else { .. };`, and of a binding of a `match` that keeps the
  error and diverges otherwise, such as
  `let e = match call() { Ok(v) => return Ok(v), Err(e) => e };`, when `Err(e)` returns it later.
* A binding of a `match` that keeps the call's `Result` and diverges otherwise, such as
  `let r = match call() { Err(e @ Error::A) => return Err(e), r => r };`, which binds `call`.
* A name that an arm of a `match` on a call, or on a binding of one, binds to the whole matched
  value, which is bound to the call like a `let` binding of it: a catch-all arm `r`, also `mut r`,
  `ref r` or with a guard, as in `r if c`, and `r @ <subpattern>`, unless the subpattern matches
  only `Ok` values, such as `r @ Ok(_)`. Each use of the name in the arm forwards the call as a use
  of a `let` binding does, with the adaptor at the use peeled: `r` in a return position, such as
  `match fs::remove_file(p) { Err(e) if e.kind() == NotFound => Ok(()), r => r }` at the fn's
  tail, `r?`, `r.map_err(Failure::Local)?`, `r.context(..)?` and `let o = r; o?`. A `let` in the
  arm that binds the name again binds what it binds instead. After an arm without a guard that
  takes every error, such as `Err(_)` or `Err(e)`, the arm only sees `Ok` values, so its name is
  bound to no call and is no error source. A plain `r => r?` arm is the exception: it forwards the
  call there too, and is reported at the call, not at its `?`. The same holds for the `match` of a
  `let` that keeps the call's `Result`. The names that an `if let` or a `while let` binds aren't
  bound to the call.
* `.clone()` of a call or of a binding of one: `let r = call(); r.clone()?`.
* A method of `self` that the file defines, even when its name is a value method's, such as
  `self.expect(b':')?`, and an awaited `.collect()`, such as `body.collect().await?`.
* An in-place scope bound with `let` whose value is returned later, such as
  `let result = async { plan().await?; Ok(()) }.await; result`, which forwards `plan`. The value may
  leave through `.context(..)`, `.with_context(..)` and the methods below that keep the receiver's
  error, but not through `.map_err(f)`, which maps the scope's errors: then the scope stays nested,
  as an in-place scope under `.map_err(f)` without the `let` does.
* A plain block or an `unsafe` block bound with `let` without `mut`, whose value is returned later,
  such as `let loaded = { let key = Key::new(id); load(key) }; loaded?`, which forwards `load` where
  `loaded` leaves, and builds the error of a tail `Err(..)` there. The block runs in place like the
  scopes of the previous item: its `?` sites and `return`s are the fn's own. Its value may leave
  through the methods below that keep the receiver's error, but not through `.context(..)`,
  `.with_context(..)` or `.map_err(f)`.
* Not a binding of a value that is always `Ok(..)`, bound with `let` without `mut`: an `Ok(..)`
  call, a block whose tail is always one, or an `if` with an `else` or a `match` whose every branch
  is always one or diverges, such as `let len: Result<usize, Error> = Ok(items.len()); len?`. It
  carries no error, so its uses need no bullet, and they are no [opaque sites](#opaque-sites).
* An awaited callable parameter, such as `fut.await?` with
  `fut: impl Future<Output = Result<..>>`, which forwards `fut`.
* A future wrapper around any of these, such as `Box::pin(call()).await?` or
  `let f = call().boxed(); f.await?`, which forwards what it wraps, as [Future
  wrappers](#future-wrappers) describes.
* `.map_err(f)`, `.context(..)` and `.with_context(..)`, which map the call's error. See [The `as`
  clause](#the-as-clause). `.context(..)` and `.with_context(..)` are such adaptors only with
  exactly one argument. Called with none or several, as a same-file `fn context(&self)` is, they are
  ordinary method calls, which forward the method, as [Contexts and `anyhow`
  fns](#contexts-and-anyhow-fns) describes.
* Methods that keep the receiver's error: `.map(..)`, `.inspect(..)` and `.inspect_err(..)`.
* Collecting the results of a mapping: in `.map(parse).collect::<Result<_, _>>()?`, the error comes
  from `parse`.
* `.and_then(f)`, which forwards both the receiver and `f`. A `.map_err(..)`, `.context(..)` or
  `.with_context(..)` after it maps the errors of both, so
  `call().and_then(|_| other()).map_err(Error::V)?` needs an `as` bullet for each of `call` and
  `other`. `.or_else(f)` forwards only `f`, but the
  parameter of a closure `f` binds the receiver's error, like an `Err(e)` arm, so
  `call().or_else(|e| if e.kind() == NotFound { Ok(()) } else { Err(e) })` forwards `call`, and
  `call().or_else(|e| Err(Error::Wrap(e)))` maps it into `Error::Wrap`. So does the parameter of the
  first closure of `.map_or_else(..)`, as in `call().map_or_else(|e| Err(e), |v| Ok(v + 1))`, unless
  a `let` of the closure's body binds the parameter's name again. `Err` itself passes the error on
  the same way: `call().or_else(Err)` and `call().map_or_else(Err, |v| Ok(v + 1))` forward `call`.
* The futures of `try_join!(..)?`, and the arms of a `select!` in a return position. `try_join!`
  awaits an async block among its futures in place, so the calls in it leave the fn.
* The `Ok(r)` binding of a `match` arm or an `if let` on a timeout, `timeout(d, f).await` or
  `timeout_at(..)`, also run by `block_on(..)`, as in `rt.block_on(timeout(d, f))`, and under
  `.map_err(..)`, `.inspect(..)`, `.inspect_err(..)` or a one-argument `.context(..)`. `r` is the
  result of `f`, traced as what a [spawned task](#spawned-tasks) runs is, so `r?` forwards the
  callee of a call `f`, and runs an async block `f` in place, as `timeout(d, f).await??` does. The
  `Err(_)` arm is the fn's own code, as usual. A task handle `f` is no such future: its `Ok(r)` is
  the task's join result, which stays an opaque site.
* A macro, which forwards itself wherever a call would forward its callee, such as
  `write!(f, "..")?`, a tail `writeln!(out, "..")`, `write!(..).map_err(Error::Fmt)?` and
  `let r = emit!(..); r?`. Its bullet names it with its `!`, and with its path for a path, such as
  ``[`tokio::task::yield_now!`]'s errors``. `select!` and `try_join!` forward their arms and
  futures instead, as the previous item says, the anyhow macros return an `anyhow::Error`
  directly, as [What builds an error](#what-builds-an-error) says, and `panic!`, `unreachable!`,
  `todo!`, `unimplemented!`, `stream!`, `try_stream!`, `matches!` and `assert_matches!` forward
  nothing.

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Self::validate`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    self.validate(&job)?;
    let plan = self.planner.plan(&job).await?;
    if plan.is_empty() {
        return self.skip(&job);
    }
    let result = self.executor.execute(plan).await;
    result?;
    match self.start(&job).await {
        Ok(_) | Err(Error::AlreadyRunning) => {}
        Err(error) => return Err(error),
    }
    let ids = job.items.iter().map(parse_id).collect::<Result<Vec<_>, _>>()?;
    self.finish(ids)
}
```

```console
$ yscope-linter example.rs
example.rs:10:45: DOC002 errors-doc: `run` forwards errors from `plan`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::plan`]'s errors.", with the method's type or trait in place of `<type>`
example.rs:12:21: DOC002 errors-doc: `run` forwards errors from `Self::skip`, but `Forwarded from calls` has no bullet for it; add "* [`Self::skip`]'s errors."
example.rs:15:11: DOC002 errors-doc: `run` forwards errors from `execute`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::execute`]'s errors.", with the method's type or trait in place of `<type>`
example.rs:16:16: DOC002 errors-doc: `run` forwards errors from `Self::start`, but `Forwarded from calls` has no bullet for it; add "* [`Self::start`]'s errors."
example.rs:20:76: DOC002 errors-doc: `run` forwards errors from `parse_id`, but `Forwarded from calls` has no bullet for it; add "* [`parse_id`]'s errors."
example.rs:21:10: DOC002 errors-doc: `run` forwards errors from `Self::finish`, but `Forwarded from calls` has no bullet for it; add "* [`Self::finish`]'s errors."
```

The `let` of a plain block and of a value that is always `Ok(..)`:

```rust
/// Loads the record.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`check`]'s errors.
fn load_record(id: u64) -> Result<Record, Error> {
    let loaded = {
        check(id)?;
        let key = Key::new(id);
        load(key)
    };
    let record = loaded?;
    let size: Result<u64, Error> = if record.is_empty() { Ok(0) } else { Ok(record.len()) };
    record.reserve(size?);
    Ok(record)
}
```

```console
$ yscope-linter example.rs
example.rs:14:24: DOC002 errors-doc: `load_record` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
```

`check(id)?` runs with the block, so its bullet is required, and `size?` needs none.

The name of a catch-all arm, used under an adaptor:

```rust
/// Runs.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`write`]'s errors.
fn e() -> Result<(), Failure> {
    match write() {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
        result => result.map_err(Failure::Local)?,
    }
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `e` maps errors from `write` into [`Failure::Local`], but its bullet has no `as` clause; write "* [`write`]'s errors, as [`Failure::Local`]."
```

With ``* [`write`]'s errors, as [`Failure::Local`].``, the fn passes.

The `Ok(r)` of a timeout:

```rust
/// Loads the record within the deadline.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the load times out.
async fn load_in_time(deadline: Duration) -> anyhow::Result<Record> {
    let record = match timeout(deadline, async { load().await }).await {
        Ok(result) => result?,
        Err(_) => bail!("timed out"),
    };
    Ok(record)
}
```

```console
$ yscope-linter example.rs
example.rs:10:29: DOC002 errors-doc: `load_in_time` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
```

### The `as` clause

The `as` clause describes an explicit, syntactically visible mapping of the callee's error, and the
rule checks its target against the mapping. An `as` clause names one target: the one error or type
that the mapping turns the callee's errors into. A callee has one bullet, whose `as` clause depends
on all the ways that its errors leave the fn:

* Every forward is unmapped: no `as`.
* Every forward is mapped the same way into one target, by the same row of the table below: that
  row's `as` clause, also for the same mapper used twice.
* The errors leave in more than one way, some mapped and some not, mapped differently, or by a
  mapping with more than one target: no `as`. Free text after the bullet may describe the mappings,
  and isn't checked, as in ``* [`load`]'s errors, mapped into [`Error::Db`] when the DB fails.``
* In an [`anyhow` fn](#anyhow-fns): no `as`, whatever the mapping.

A mapping's targets are every value that it can produce:

* the tail of a closure, a `let` closure or a mapper fn, and each of its `return` values;
* each branch of an `if` or a `match` among them;
* for a branch that converts the error, such as `err.into()` or `Error::from(err)`, the
  conversion's target, and for a branch that passes the error on, such as `err`, or that calls a
  mapper the rule can't resolve, a target that the rule can't name.

The targets that the rule can't name count as one together, and so does a variant built in more
than one branch. A branch that never produces a value, such as `_ => unreachable!()` or
`panic!(..)`, is no target. With exactly one target, the bullet takes ``as`` that target. With more
than one, it takes no `as` clause, the targets aren't checked, and the free text may name them.
This holds for a closure or a fn path in `.map_err(..)`, for a helper given the error of an
`Err(e)` arm, as in `Err(e) => Err(to_error(e))`, and for a `Returned directly` bullet of an error
that such a mapper maps, such as a traced task's join error. An `as` clause that lists more than one
link, joined by ` or `, is reported whatever the mapping.

Each row of the table is one way:

| Code | `as` |
| --- | --- |
| `call()?`, a tail `call()`, `Err(e) => Err(e)` (an implicit `From` through `?`, or none) | none |
| `.map_err(E::V)`, `.map_err(\|e\| E::V(e))`, `Err(e) => Err(E::V(e))`, `.or_else(\|e\| Err(E::V(e)))` | ``as [`E::V`]`` |
| a closure or a mapper fn with more than one target, such as `\|e\| if c { E::A } else { E::B }`, `\|e\| if c { E::A } else { e.into() }` or one with a `return` of another target | none |
| a mapper that builds a tuple variant around another value, `.map_err(\|e\| E::V(T::new(e)))`, `.map_err(\|_\| E::V(Inner::X))`, `Err(e) => Err(E::V(T::new(e)))` | ``as [`E::V`]`` |
| `.map_err(Into::into)`, `.map_err(From::from)`, `.map_err(Box::new)`, `\|e\| e.into()`, `Err(e) => Err(e.into())` | ``as [`E`]``, the fn's error type, or one variant of it |
| `.map_err(X::from)`, `\|e\| X::from(e)`, `Err(e) => Err(X::from(e))` | ``as [`X`]``, or one variant of it |
| `.map_err(\|e\| e)` | none |
| `.context(..)`, `.with_context(..)`, `Err(e.context(..))`, `Err(e).context(..)`, `Err(anyhow!(e))`, `bail!(e)` in a non-`anyhow` fn | ``as [`anyhow::Error`]`` |
| anything in an [`anyhow` fn](#anyhow-fns) | none |
| a callee whose errors leave in more than one way, such as `load()?` beside `load().map_err(E::V)?`, or `.map_err(E::A)` beside `.map_err(E::B)` | none |
| a mapper the rule can't resolve, such as a fn in another file, a fn qualified by a module or a name that no fn in scope has, `.map_err(other::to_status)` | ``as [..]`` with one link, whose target isn't checked |

A closure's `return` value is a target, so this mapping has two:

```rust
/// Loads.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, as [`Error::Other`].
pub fn run3() -> Result<(), Error> {
    load().map_err(|err| {
        if is_missing(&err) {
            return Error::NotFound;
        }
        Error::Other
    })?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `run3` forwards errors from `load` in more than one way (mapped into [`Error::Other`] and mapped into [`Error::NotFound`]), which takes no `as` clause, but its bullet says ", as [`Error::Other`]"; write "* [`load`]'s errors."
```

The bullet without `as` may name the targets in its free text:

```rust
/// Loads.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, mapped into [`Error::NotFound`] when the item is missing and into
///   [`Error::Other`] otherwise.
pub fn run3() -> Result<(), Error> {
    load().map_err(|err| {
        if is_missing(&err) {
            return Error::NotFound;
        }
        Error::Other
    })?;
    Ok(())
}
```

A branch that passes the error on, or converts it, is a target too, which the finding lists as
`mapped another way`. A conversion alone has one target, its type, so its `as` clause names the type
or one variant of it, never a list:

```rust
/// Loads.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, as [`Error::NotFound`].
/// * [`store`]'s errors, as [`Error::A`] or [`Error::B`].
pub fn run() -> Result<(), Error> {
    load().map_err(|err| if is_missing(&err) { Error::NotFound } else { err.into() })?;
    store().map_err(Into::into)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `run` forwards errors from `load` in more than one way (mapped into [`Error::NotFound`] and mapped another way), which takes no `as` clause, but its bullet says ", as [`Error::NotFound`]"; write "* [`load`]'s errors."
example.rs:8:1: DOC002 errors-doc: `run` converts errors from `store` into [`Error`], but its bullet says ", as [`Error::A`] or [`Error::B`]", which names more than one target; write "* [`store`]'s errors, as [`Error`]."
```

An implicit conversion through `?` gets no `as`, because the rule can't check it: it would need the
callee's error type and the `From` impls in other files. A mapping the reader should see is written
explicitly in the code, `.map_err(|_| ClientError::MalformedData)?`, which needs the `as` and is
checked.

A target spelled as the mapper spells it is accepted, and so is the variant that a `From` conversion
of the same file builds from it. A target that isn't a link, such as a literal `[..]`, gets a format
finding.

The target of a mapper that builds a tuple variant is the variant, whatever its arguments build. A
constructor or a variant nested in the arguments, such as the `Detail` of
`WireError::Overflow(Detail::new(e))`, is never the target:

```rust
/// Converts the length.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`u32::try_from`]'s errors, as [`Detail`].
pub fn wire_length(n: usize) -> Result<u32, WireError> {
    u32::try_from(n).map_err(|e| WireError::Overflow(Detail::new(e)))
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `wire_length` maps errors from `u32::try_from` into [`WireError::Overflow`], but its bullet says ", as [`Detail`]"; write "* [`u32::try_from`]'s errors, as [`WireError::Overflow`]."
```

The same holds for a mapped join failure, such as the ``[`tokio::task::JoinError`], as
[`Error::Join`]`` of `.map_err(|e| Error::Join(Detail::new(e)))`. An error returned directly in a
wrapping variant is documented by that variant too, as in ``[`Outer::V`]`` for
`Err(Outer::V(Inner::X))`.

The fn's error type `E` is the path of the `Result`'s error type without its generic arguments, so a
conversion in a fn that returns `Result<T, Box<dyn Error>>` takes ``as [`Box`]``.

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`store`]'s errors.
/// * [`compress`]'s errors, as [`Error::Compression`].
fn run(&self, job: Job) -> Result<(), Error> {
    serialize(&job).map_err(Error::Serialization)?;
    compress(&job).map_err(|error| Error::Compression(error.to_string()))?;
    send(&job).map_err(to_status)?;
    store(&job).map_err(Into::into)?;
    load(&job)?;
    load(&job).map_err(Error::Load)?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `run` converts errors from `store` into [`Error`], but its bullet has no `as` clause; write "* [`store`]'s errors, as [`Error`]."
example.rs:10:50: DOC002 errors-doc: `run` maps errors from `serialize` into [`Error::Serialization`], but `Forwarded from calls` has no bullet for it; add "* [`serialize`]'s errors, as [`Error::Serialization`]."
example.rs:12:34: DOC002 errors-doc: `run` maps errors from `send` with `to_status`, which `errors-doc` can't resolve, but `Forwarded from calls` has no bullet for it; add "* [`send`]'s errors, as [..].", naming what the errors become in place of `[..]`
example.rs:14:15: DOC002 errors-doc: `run` forwards errors from `load` in more than one way (unmapped and mapped into [`Error::Load`]), but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
```

`load`'s errors leave both unmapped and mapped, so its one bullet takes no `as` clause. This section
documents each of them:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, the second time mapped into [`Error::Load`].
/// * [`serialize`]'s errors, as [`Error::Serialization`].
/// * [`compress`]'s errors, as [`Error::Compression`].
/// * [`send`]'s errors, as [`Status`], which `to_status` maps them into.
/// * [`store`]'s errors, as [`Error`].
fn run(&self, job: Job) -> Result<(), Error> {
    serialize(&job).map_err(Error::Serialization)?;
    compress(&job).map_err(|error| Error::Compression(error.to_string()))?;
    send(&job).map_err(to_status)?;
    store(&job).map_err(Into::into)?;
    load(&job)?;
    load(&job).map_err(Error::Load)?;
    Ok(())
}
```

A callee mapped into different errors takes no `as` clause either, and the finding lists the ways:

```rust
/// Loads twice.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, as [`Error::Io`] or [`Error::Db`].
fn two_maps() -> Result<(), Error> {
    load().map_err(Error::Io)?;
    load().map_err(Error::Db)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `two_maps` forwards errors from `load` in more than one way (mapped into [`Error::Io`] and mapped into [`Error::Db`]), which takes no `as` clause, but its bullet says ", as [`Error::Io`] or [`Error::Db`]"; write "* [`load`]'s errors."
```

The bullet may describe the mappings in its free text:

```rust
/// Loads twice.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, mapped into [`Error::Io`] the first time and [`Error::Db`] the second.
fn two_maps() -> Result<(), Error> {
    load().map_err(Error::Io)?;
    load().map_err(Error::Db)
}
```

### Contexts and `anyhow` fns

In an [`anyhow` fn](#anyhow-fns), whose bullets take no `as` clause, `.context(..)` and
`.with_context(..)` on a call forward that call like any other adaptor, whatever the call returns,
so the call needs its bullet under `Forwarded from calls`. An ``[`anyhow::Error`] if ..`` head under
`Returned directly` documents only the errors that the fn builds itself, with `bail!(..)`,
`ensure!(..)`, or `anyhow!(..)` in `Err(..)` or `.ok_or_else(|| ..)`:

```rust
use anyhow::Context;

/// Loads the config.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if `enabled` is false.
fn load(enabled: bool, path: &std::path::Path) -> anyhow::Result<String> {
    anyhow::ensure!(enabled, "disabled");
    let text = std::fs::read_to_string(path).context("failed to read")?;
    Ok(text)
}
```

```console
$ yscope-linter example.rs
example.rs:12:71: DOC002 errors-doc: `load` forwards errors from `std::fs::read_to_string`, but `Forwarded from calls` has no bullet for it; add "* [`std::fs::read_to_string`]'s errors."
```

The head documents the `ensure!`, and a bullet for `std::fs::read_to_string` documents the call.

These forms each forward the call, which needs its bullet:

* `call().context(..)` and `call().with_context(..)`, also on an awaited call, and on a binding of a
  call, as in `let r = load(); r.context(..)?`;
* `Err(e).context(..)`, `Err(e.context(..))`, `bail!(e)` and `Err(anyhow!(e))`, where `e` is the
  `Err(e)` binding of a call;
* `result.context(..)` in a catch-all arm, `result => ..`, of a `match` on a call;
* a context inside a closure passed to a call, as in `retry(|| load().context(..))?`, and each call
  of a closure passed to a call under a context, as in `retry(|| load()).context(..)?`.

A context on a value that isn't a call, such as a parameter, is an [opaque site](#opaque-sites).

On an `Option`, a context turns a `None` into an error, but syntax can't tell an `Option` receiver
from a `Result` one. So a callee that returns an `Option` is a forward too, and its bullet stands
for the `None` case:

```rust
use anyhow::Context;
use anyhow::Result;

/// Connects to the server.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if `SERVER_URL` isn't set.
///
/// ## Forwarded from calls
///
/// * [`connect`]'s errors.
fn connect_from_env() -> Result<Connection> {
    let url = std::env::var_os("SERVER_URL").context("`SERVER_URL` isn't set")?;
    connect(&url).context("failed to connect")
}
```

```console
$ yscope-linter example.rs
example.rs:16:79: DOC002 errors-doc: `connect_from_env` forwards errors from `std::env::var_os`, but `Forwarded from calls` has no bullet for it; add "* [`std::env::var_os`]'s errors."
```

A bullet for `std::env::var_os` documents the `None` case, and the head, which documents nothing the
fn builds, is removed:

```rust
use anyhow::Context;
use anyhow::Result;

/// Connects to the server.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`connect`]'s errors.
/// * [`std::env::var_os`]'s errors, when `SERVER_URL` isn't set.
fn connect_from_env() -> Result<Connection> {
    let url = std::env::var_os("SERVER_URL").context("`SERVER_URL` isn't set")?;
    connect(&url).context("failed to connect")
}
```

The rule doesn't report the left-over head as stale, since a head that names an `anyhow` fn's error
type never is. To keep the `None` as an error that the fn builds, write it as one, as in
`std::env::var_os("SERVER_URL").ok_or_else(|| anyhow!("SERVER_URL isn't set"))?` or
`let Some(url) = std::env::var_os("SERVER_URL") else { bail!("..") };`, which the head documents.

Outside an `anyhow` fn, they map the call's error into `anyhow::Error`, which the bullet names:
``* [`connect`]'s errors, as [`anyhow::Error`].``

anyhow's adaptors take exactly one argument, so only a call with one is read as one. A call with
none or several, such as one of a same-file `fn context(&self)`, is an ordinary method call, which
forwards the method:

```rust
impl Job {
    fn context(&self) -> Result<Context, Error> {
        Context::load(self.id)
    }

    /// Reads the context.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Context::check`]'s errors, as [`anyhow::Error`].
    fn read(&self) -> Result<Context, Error> {
        let context = self.context()?;
        context.check().context("invalid context")?;
        Ok(context)
    }
}
```

```console
$ yscope-linter example.rs
example.rs:14:37: DOC002 errors-doc: `read` forwards errors from `Self::context`, but `Forwarded from calls` has no bullet for it; add "* [`Self::context`]'s errors."
```

### Closures, async blocks and nested items

A `?` inside a closure, an `async` block or a `try` block belongs to that closure or block, not to
the fn, unless the closure runs in place, as described below. Nested fn items are checked on their
own. So none of these is a forward of the fn:

```rust
/// Queues the upload.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Queue::push`]'s errors.
fn queue_upload(&self, job: Job) -> Result<(), Error> {
    let ids: Vec<u64> = job.items.iter().filter_map(|item| parse_id(item).ok()).collect();
    let task = async move {
        upload(&ids).await?;
        Ok::<(), Error>(())
    };
    self.queue.push(task)
}
```

A closure or an async block passed to a call is part of the fn when the call's error leaves it, as
[Closures passed to a call](#closures-passed-to-a-call) describes, and so is what a spawned task
runs when the fn awaits the task, as [Spawned tasks](#spawned-tasks) describes.

An async block that the fn awaits directly, such as `async { .. }.await?`, runs in place too: its
`?` sites, `return`s and value are the fn's own, and its value leaves the fn where the `.await`
does. So `async { load().await?; Ok(()) }.await?` forwards `load`, and an opaque site in the block
is a site at the fn's own depth.

A closure that runs in place is part of the fn when the call's value leaves the fn, in a return
position. Its value is the call's value, so its `?` sites, `return`s, anyhow macros and value are
checked as the fn's own. Its value and `return` values leave the fn where the call does, so a `?`
after the call converts them with `From`, as it converts the call's value. Two kinds of closures run
in place, unless the closure is `async` or its body is an `async` block, also behind a [future
wrapper](#future-wrappers), as in `(|| Box::pin(async { .. }))()`:

* The only argument of a fn whose last segment is `scope` or `block_in_place`, such as
  `std::thread::scope(|scope| ..)` and `tokio::task::block_in_place(|| ..)`.
* A closure called on the spot, `(|| ..)()`.

A closure bound with `let` and called by name runs in place too, as [Closures called by
name](#closures-called-by-name) describes.

The call has no errors of its own, so a ``[`std::thread::scope`]'s errors.`` bullet is reported as
stale, and the closure's callees are asked for instead.

The `?` sites of closures that the fn spawns without awaiting or joining the task, such as the ones
passed to `std::thread::spawn` and `scope.spawn(..)` below, stay the closure's. So do those of a
closure called on the spot, or a `let` closure called by name, whose result the fn handles, as the
`cleanup` below:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    let handle = std::thread::spawn(move || notify(&job.id));
    std::thread::scope(|scope| {
        scope.spawn(|| flush(&job));
        load(&job)?;
        store(&job)
    })?;
    let cleanup = (|| {
        remove(&job)?;
        Ok::<(), Error>(())
    })();
    if let Err(error) = cleanup {
        warn(error);
    }
    (|| {
        compress(&job)?;
        Ok(())
    })()
}
```

```console
$ yscope-linter example.rs
example.rs:14:7: DOC002 errors-doc: `run` forwards errors from `store`, but `Forwarded from calls` has no bullet for it; add "* [`store`]'s errors."
example.rs:23:23: DOC002 errors-doc: `run` forwards errors from `compress`, but `Forwarded from calls` has no bullet for it; add "* [`compress`]'s errors."
```

### Closures called by name

A call of a closure bound with `let`, by its name, such as `inner(1)` after `let inner = |x| ..;`,
runs the closure there, as `(|x| ..)(1)` does. So the rule treats it as a closure that runs in
place: when the call is in a return position, the closure is part of the fn. A return position is
the operand of `?`, the fn's tail or a `return` value, directly or through a block, an `if` or
`else` branch, a `match` arm or a `select!` arm, after peeling `.await` and conversions such as
`.into()`. Then:

* The closure's `?` sites, `return`s, anyhow macros and value are checked as the fn's own, and leave
  the fn at the call, so a `?` after the call converts them with `From`, as it converts the call's
  value. The closure's own error adaptors map its calls, so
  `let create = |d| create_dir_all(d).context(".."); create(a)?` forwards `create_dir_all` in an
  anyhow context.
* The closure's parameters hide the fn's bindings of the same names inside its body.
* The same holds for a call bound with `let` whose value leaves the fn later, as in
  `let r = inner(1); r?`, as for an in-place scope bound with `let`, which [What
  forwards](#what-forwards) describes.
* The same holds for a call whose error a `match` or an `if let` on it passes on, such as
  `match inner(1) { Err(e) => return Err(e), .. }` or `if let Err(e) = inner(1) { return Err(e); }`.
  The same `match` on a binding of the call, as in
  `let r = inner(1); match r { Err(e) => return Err(e), .. }`, forwards only the call in the
  closure's value, as [What forwards](#what-forwards) describes.
* It holds recursively: a `let` closure called in a return position inside a closure that is part of
  the fn is unwrapped too, whether that closure is an unwrapped `let` closure, a closure that runs
  in place, a closure passed to a call in a return position or what a traced spawned task runs. So
  `std::thread::scope(|_| inner(1))?`, `retry(|| inner(1))?` and
  `tokio::spawn(async move { inner(1) }).await??` run `inner` too.

In the two fns below, `run` calls `inner` directly, and `run_nested` calls it inside `outer`, so
both forward `load` and `store`:

```rust
/// Loads and stores the record.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`other`]'s errors.
fn run() -> anyhow::Result<()> {
    let inner = |x: u32| -> anyhow::Result<()> {
        load(x)?;
        store(x)
    };
    inner(1)?;
    other()
}

/// Loads and stores the record through nested closures.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`other`]'s errors.
fn run_nested() -> anyhow::Result<()> {
    let outer = |x: u32| -> anyhow::Result<()> {
        let inner = |y: u32| -> anyhow::Result<()> {
            load(y)?;
            store(y)
        };
        inner(x)?;
        Ok(())
    };
    outer(1)?;
    other()
}
```

```console
$ yscope-linter example.rs
example.rs:13:13: DOC002 errors-doc: `run` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
example.rs:13:13: DOC002 errors-doc: `run` forwards errors from `store`, but `Forwarded from calls` has no bullet for it; add "* [`store`]'s errors."
example.rs:33:13: DOC002 errors-doc: `run_nested` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
example.rs:33:13: DOC002 errors-doc: `run_nested` forwards errors from `store`, but `Forwarded from calls` has no bullet for it; add "* [`store`]'s errors."
```

The fix adds ``* [`load`]'s errors.`` and ``* [`store`]'s errors.`` to both sections.

A closure called in return positions more than once contributes its errors once, at the first such
call. A later call that maps or converts them in another way adds them as it maps them, at that
call, such as `retry(|| inner(2)).map_err(Error::Retry)?` after `inner(1)?`, or a tail `inner(2)`
after `inner(1)?`, whose errors no `?` converts.

The findings of the closure are where the call's value leaves the fn, not in the closure: at the
call's `?`, or at the closure's name when the call is the fn's tail or a `return` value. For a call
bound with `let`, they are where the binding leaves: at the `?` of `r?` after `let r = inner(1);`,
or at the closure's name in `let r = inner(1);` when `r` leaves as the fn's tail or a `return`
value. So a statement-level `allow(errors-doc)` goes on the statement that holds them: the call's
statement, as for a `let` closure [passed by name](#closures-passed-to-a-call), or, for a bound
call, the `r?` statement or the `let r = inner(1);` statement. An `allow` on the closure's `let`
covers nothing:

```rust
/// Starts the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Client::start_job`]'s errors, which also cover a closed client.
fn start(&self) -> Result<JobId, Error> {
    // yscope-linter: allow(errors-doc): a closed client fails as `start_job` does
    let attempt = |retries: u32| {
        if self.closed {
            return Err(Error::Closed);
        }
        let job = self.client.create_job(retries)?;
        self.client.start_job(job)
    };
    let job_id = attempt(3)?;
    Ok(job_id)
}
```

```console
$ yscope-linter example.rs
example.rs:9:5: LNT003 unused-suppression: this suppression of errors-doc covers no finding on lines 10-16; remove it
example.rs:17:28: DOC002 errors-doc: `start` forwards errors from `create_job`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::create_job`]'s errors.", with the method's type or trait in place of `<type>`
example.rs:17:28: DOC002 errors-doc: `start` returns [`Error::Closed`] directly, but `Returned directly` has no bullet for it; add "* [`Error::Closed`] if ..."
```

With the `allow` above `let job_id = attempt(3)?;` instead, the fn passes. An opaque site in the
closure keeps its own position. It is at the fn's own depth, so it needs its own
`allow(errors-doc-opaque)` on its statement, and a confirmed one needs
[`Forwarded from values`](#forwarded-from-values).

These calls keep the closure's errors to it, as they keep those of a closure that runs in place:

* A call whose result the fn handles itself, such as `if inner(1).is_err() { .. }` or
  `let r = inner(1); if let Err(e) = r { .. }`.
* A call under `.context(..)`, `.with_context(..)` or `.map_err(..)`, such as
  `inner(1).context("..")?`, or one whose value is bound with `let` and leaves the fn under one,
  such as `let r = inner(1); r.context("..")?`. Only the call in the closure's value is forwarded
  then, after peeling its own adaptors, and mapped by the adaptor at the call. When the closure's
  value isn't a call, the call is an opaque site, as [Known limits and when to
  suppress](errors-doc-opaque.md#known-limits-and-when-to-suppress) describes.

The second differs from a `let` closure passed by name to a call under an adaptor, such as
`retry(attempt).map_err(Error::Retry)?`, which [Closures passed to a
call](#closures-passed-to-a-call) unwraps, mapped by the adaptor. A closure that the fn calls itself
follows the rule of the closure it would be if written in place, so writing `(|| ..)()` as
`let f = || ..; f()` doesn't change what the section must document, except for a bound value that
leaves the fn under `.context(..)` or `.with_context(..)`, whose adaptor the in-place closure
ignores, as [Known limits and when to suppress](#known-limits-and-when-to-suppress) describes. In
this fn, `validate` stays the closure's, and only `push` is forwarded, as [`Error::Push`]:

```rust
/// Syncs the pending batch.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Client::push`]'s errors, as [`Error::Push`].
fn sync(&self) -> Result<(), Error> {
    let push = |batch: &Batch| {
        self.validate(batch)?;
        self.client.push(batch)
    };
    if push(&self.pending).is_err() {
        tracing::warn!("Retrying the push.");
    }
    push(&self.pending).map_err(Error::Push)?;
    Ok(())
}
```

An `async` closure, or one whose body is an async block, also behind a [future
wrapper](#future-wrappers), as in `|| Box::pin(async { .. })`, doesn't run its body when it is
called, so its call forwards only the callee of the closure's value, as before. So does a call that
the rule can't unwrap: a call inside a closure that runs elsewhere, such as
`std::thread::spawn(move || inner(1))`, an untraced `tokio::spawn(..)` or `.for_each(|x| inner(x))`,
and a call of a closure that returns an `Option` or is defined in a macro body. A call of a closure
that declares a return type that isn't a `Result`, such as `let make = || -> Ctx { .. };`, forwards
nothing, as [Closure values](#closure-values) describes.

Besides closures, only a type's constructor fn passes through a `let`: a path whose last segment
starts with a lowercase letter or `_`, qualified by an upper camel case type that isn't the fn's
`Self` type, other than a conversion fn such as `Error::from` or `Box::new`. So
`let to_decode_error = DecodeError::new;` is followed as
`let to_decode_error = |e| DecodeError::new(e);` is: `to_decode_error(e)?` forwards
`DecodeError::new`, and `Err(to_decode_error(e))` and `.map_err(to_decode_error)` build a
`DecodeError`, as an [error factory](#what-builds-an-error) does. Another `let` that binds a fn
path, such as `let fetch = Self::load;`, isn't followed to the fn it binds: each call of the binding
is reported, with the path to call instead, and forwards nothing, so a bullet for another function
whose last segment is `fetch` documents nothing:

```rust
impl Store {
    /// Fetches two records.
    ///
    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The first record.
    /// * The second record.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Other::fetch`]'s errors.
    fn fetch_pair(&self, a: u64, b: u64) -> Result<(Record, Record), Error> {
        let fetch = Self::load;
        Ok((fetch(self, a)?, fetch(self, b)?))
    }
}
```

```console
$ yscope-linter example.rs
example.rs:15:5: DOC002 errors-doc: "[`Other::fetch`]'s errors" names a function whose errors `fetch_pair` never forwards
example.rs:18:13: DOC002 errors-doc: `fetch_pair` calls `Self::load` through `fetch`, a `let` binding that `errors-doc` doesn't follow; call `Self::load` directly
example.rs:18:30: DOC002 errors-doc: `fetch_pair` calls `Self::load` through `fetch`, a `let` binding that `errors-doc` doesn't follow; call `Self::load` directly
```

Calling `Self::load(self, a)?` and `Self::load(self, b)?` and documenting
``[`Self::load`]'s errors.`` fixes it. A fn path is a path whose last segment starts with a
lowercase letter or `_`, and that is qualified, such as `Self::load` or `fs::read`, or that names no
parameter of the fn and no local binding, such as `parse`. An alias of such a binding, as in
`let get = fetch;`, binds the same fn path. A call of the binding is reported wherever it is, also
in a closure or in a call whose result the fn handles.

### Closures passed to a call

What leaves the fn at a call such as `retry(3, || ..)` is whatever `retry` returns, and only
`retry`'s body decides what happens to the errors of the closure. The rule can't read that body, so
it uses a heuristic. It unwraps a closure or an async block passed to a call when both of these
hold:

1. **The closure returns errors:** its body has at least one exit: a `?`, an `Err(..)` or a
   `return Err(..)` that leaves the closure, an anyhow macro, or a value that is a fallible call or
   a binding of one. A call that is the closure's value counts as a fallible call unless the file
   declares it to return something other than a `Result`, as [Closure values](#closure-values)
   describes, or it is a method that returns its receiver's value, such as `.clone()` or
   `.unwrap_or(..)`. A macro that is the closure's value counts too, as a callee like a fn, such as
   the `json!(..)` of `|| json!(x)`. A closure whose value is `Ok(..)` or a plain value, such as
   `|| 1` or `|| self.cached.clone()`, adds nothing, and so does a closure that declares a return
   type that isn't a `Result`, such as `|| -> HookContext { .. }`.
2. **The call's result leaves the fn:** the call is in a return position, after peeling `.await` and
   error adaptors, also through a binding that is returned later or a `match` or `if let` arm that
   passes its error on. A call whose result the fn handles itself, such as
   `let r = retry(..); if r.is_err() { .. }`, keeps its closures nested.

The closure's exits are then documented in the fn's subsections as if the fn ran the closure, and
the call itself needs a bullet under `Forwarded from calls`, since the function may add errors of
its own:

```rust
/// Starts the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`retry`]'s errors.
fn start(&self, job: Job) -> Result<JobId, Error> {
    retry(3, || {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        self.client.start_job(&job)
    })
}
```

```console
$ yscope-linter example.rs
example.rs:11:20: DOC002 errors-doc: `start` returns [`Error::Closed`] directly, but `Returned directly` has no bullet for it; add "* [`Error::Closed`] if ..."
example.rs:13:21: DOC002 errors-doc: `start` forwards errors from `start_job`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::start_job`]'s errors.", with the method's type or trait in place of `<type>`
```

The fix adds ``* [`Error::Closed`] if the client is closed.`` under `Returned directly` and
``* [`Client::start_job`]'s errors.`` under `Forwarded from calls`. The same holds for:

* each closure of a call that takes several, such as `with_both(|| load(), |x| store(x))`;
* a closure behind a [future wrapper](#future-wrappers), such as `retry(Box::new(|| ping()))`, also
  when the boxed closure is bound with `let` and passed by name, as in
  `let c = Box::new(|| ping()); retry(3, c)`, since a boxed closure is called as the closure is;
* a `let` closure passed by name, such as `retry(3, attempt)`, `retry(3, &attempt)` or
  `retry(3, Box::new(attempt))`, whose findings are at the call, as for a closure written in it,
  also under an error adaptor at the call, unlike a `let` closure that the fn calls by name itself,
  as in `attempt()?`, which [Closures called by name](#closures-called-by-name) describes;
* an async block written in the call, such as `self.spawn_body(async move { .. })`, also behind a
  [future wrapper](#future-wrappers), such as `Box::pin(..)` or `.boxed()`, and a closure whose body
  is one, but not an async block bound with `let` and passed by name;
* a closure passed to a call inside an unwrapped closure, as in `outer(|| inner(|| load()))`, as
  long as each call is in a return position.

The call's error adaptor maps the closure's exits as it maps the call. In
`retry(|| ping()).map_err(Error::Retry)?`, both bullets are
``[`retry`]'s errors, as [`Error::Retry`].`` and ``[`ping`]'s errors, as [`Error::Retry`].``, and an
error that the closure builds, such as `Error::Closed`, needs
``[`Error::Closed`], as [`Error::Retry`], if ..``. A conversion, such as `.map_err(Into::into)`,
leaves a mapping inside the closure as it is, so
`retry(|| read(p).map_err(Error::Io)).map_err(Into::into)?` needs
``[`retry`]'s errors, as [`Error`].`` and ``[`read`]'s errors, as [`Error::Io`].``.

> [!NOTE]
> **Assumption.** A function that takes a fallible closure, and whose result the fn returns, passes
> the closure's errors on unchanged. The rule can't check this: the function's body is usually in
> another crate or file. When the assumption is wrong for a call, because the function wraps,
> replaces or swallows the closure's errors, the documentation the rule asks for is wrong too.
> Suppress the `errors-doc` findings of that call with a statement-level `allow(errors-doc)` whose
> reason says what the function does with the errors, and document the errors that really leave the
> fn, for example in free text after the call's bullet.

```rust
/// Starts the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`retry_with_backoff`]'s errors, which replace the attempts' errors.
fn start(&self) -> Result<(), Error> {
    // yscope-linter: allow(errors-doc): it replaces the attempts' errors with its own
    retry_with_backoff(|| {
        self.client.start_job()?;
        Ok(())
    })
}
```

Without the `allow`, the rule asks for the attempt's call:

```rust
/// Starts the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`retry_with_backoff`]'s errors, which replace the attempts' errors.
fn start(&self) -> Result<(), Error> {
    retry_with_backoff(|| {
        self.client.start_job()?;
        Ok(())
    })
}
```

```console
$ yscope-linter example.rs
example.rs:10:32: DOC002 errors-doc: `start` forwards errors from `start_job`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::start_job`]'s errors.", with the method's type or trait in place of `<type>`
```

The findings of a `let` closure passed by name are at the call, not in the closure: at the call's
`?`, or at the function's name when the call is the fn's tail or a `return` value. So the `allow`
goes on the call's statement in that form too, and an `allow` on the `let` covers nothing:

```rust
/// Starts the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`retry_with_backoff`]'s errors, which replace the attempts' errors.
fn start(&self) -> Result<(), Error> {
    let attempt = || {
        if self.closed {
            return Err(Error::Closed);
        }
        self.client.start_job()
    };
    // yscope-linter: allow(errors-doc): it replaces the attempts' errors with its own
    let job_id = retry_with_backoff(attempt)?;
    Ok(job_id)
}
```

Without the `allow`, both of the closure's exits are reported at the `?` of the call:

```rust
/// Starts the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`retry_with_backoff`]'s errors, which replace the attempts' errors.
fn start(&self) -> Result<(), Error> {
    let attempt = || {
        if self.closed {
            return Err(Error::Closed);
        }
        self.client.start_job()
    };
    let job_id = retry_with_backoff(attempt)?;
    Ok(job_id)
}
```

```console
$ yscope-linter example.rs
example.rs:15:45: DOC002 errors-doc: `start` forwards errors from `start_job`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::start_job`]'s errors.", with the method's type or trait in place of `<type>`
example.rs:15:45: DOC002 errors-doc: `start` returns [`Error::Closed`] directly, but `Returned directly` has no bullet for it; add "* [`Error::Closed`] if ..."
```

An `allow(errors-doc)` doesn't confirm an opaque site in the closure. Such a site is at the fn's own
depth, so it needs its own `allow(errors-doc-opaque)`, and a confirmed one needs
[`Forwarded from values`](#forwarded-from-values).

A fn path or a callable parameter passed by name isn't unwrapped, and it isn't the call either: only
the callee forwards the call's errors, since the callee's own docs cover what it does with its
arguments. So `helper(a, b).await?`, `retry(3, grpc_call, is_ok).await` and
`cell.get_or_try_init(Self::init).await?` need a bullet for `helper`, `retry` and
`OnceCell::get_or_try_init`, and a bullet for an argument is stale:

```rust
/// Calls the service.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * `grpc_call`'s errors.
/// * [`is_ok`]'s errors.
async fn call(grpc_call: impl FnMut() -> Fut) -> Result<Reply, Status> {
    retry(3, grpc_call, is_ok).await
}

fn is_ok(status: &Status) -> bool {
    status.ok()
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: "`grpc_call`'s errors" names a function whose errors `call` never forwards
example.rs:8:1: DOC002 errors-doc: "[`is_ok`]'s errors" names a function whose errors `call` never forwards
example.rs:10:5: DOC002 errors-doc: `call` forwards errors from `retry`, but `Forwarded from calls` has no bullet for it; add "* [`retry`]'s errors."
```

The fix replaces both bullets with ``* [`retry`]'s errors.``. To document the errors of an argument
beside the call's bullet, pass a closure that calls it, such as
`retry(3, || async { grpc_call().await }, is_ok)`, which is unwrapped as above. A `let` closure
passed by name is unwrapped too.

These calls keep rules of their own and don't unwrap their closures:

* A call that runs a closure in place, such as `std::thread::scope(|_| ..)`, as above.
* The adaptors and sinks that the rule resolves itself: `.map(f)`, `.and_then(f)`, `.or_else(f)`,
  `.map_err(f)`, `.ok_or_else(f)`, `.map_or_else(..)`, `.unwrap_or_else(f)`, `.try_for_each(f)`,
  `.collect()`, `try_join_all(..)` and the other methods whose closures get an item, a value or an
  error, including those whose closures get an `Ok` value, such as `.map_ok(f)`.
* `timeout(..)`, `timeout_at(..)` and `block_on(..)`: `timeout(d, f)??` forwards the callee of `f`
  or runs an async block `f` in place, and so does `block_on(async { .. })`.
* A spawn fn with one argument, such as `tokio::spawn(..)` or `spawn_blocking(..)`, which [Spawned
  tasks](#spawned-tasks) traces, and the fns that run a closure elsewhere, `spawn_scoped`,
  `spawn_local` and `spawn_on`.

These adaptors, sinks and spawn fns have no errors of their own, so they still forward a fn named to
them: `load().and_then(parse)?` and `items.map(parse).collect::<Result<_, _>>()?` forward `parse`,
and a traced `spawn_blocking(compute).await??` forwards `compute`.

### Closure values

The value of a closure passed to a call is often a call that can't fail, such as a constructor or a
getter. The rule reads syntax, not types, so it reads the return type that the file declares for
the called fn, and a call whose declared return type isn't a `Result` is no exit of the closure:

* a free fn of the file called by its name, such as `|| make_context(id)`;
* an inherent fn of the file called through `Self::`, a name of `Self` or its type's name, such as
  `|| Self::job(id)` or `|| HookContext::job(id)` inside the file's `impl HookContext`, and a
  method with a `self` receiver called as `self.name(..)`, such as `|| self.hook_context(id)`;
* a callable parameter whose `Fn`, `FnMut` or `FnOnce` bound, or fn pointer type, declares such an
  output, such as `build: impl FnOnce() -> HookContext`, `F: FnOnce() -> HookContext`, inline or in
  the `where` clause, or `notify: &dyn Fn(u64)`, also behind `&`, `Box` or `Pin`.

A constructor builds a value, so it is no exit either, and needs no bullet and no annotation: a
call of a variant or a tuple struct, whose path's last segment is in upper camel case other than
`Ok`, `Some` and `Err`, such as `|| Error::NotFound(id)`, `|| Self::NotFound(id)` or
`|| Wrapper(id)`, a variant path and a struct literal. These are the constructors that [What builds
an error](#what-builds-an-error) reads by their spelling. A constructor fn such as `Type::new(..)`
stays a call, read by its declared return type as below:

```rust
/// Waits.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`wait`]'s errors.
pub fn run(id: u64) -> Result<(), Error> {
    wait(|| Error::NotFound(id))?;
    wait(|| Error::not_found(id))
}
```

```console
$ yscope-linter example.rs
example.rs:10:20: DOC002 errors-doc: can't tell whether `Error::not_found` can fail: add "* [`Error::not_found`]'s errors." if it can, or declare the closure's return type, as in `|..| -> T { .. }`, if it can't
```

The first closure builds `Error::NotFound`, so it adds nothing. A variant call that the closure
awaits, a call under an error adaptor in the closure, such as `|| Step::Load(id).map_err(..)`, and
a variant call at the fn's own tail or `?` stay calls, as below. `|| Err(Error::NotFound(id))`
returns the error, as any `Err(..)` does.

A closure value is the value of a closure or an async block, through blocks, `if` and `match`, or a
`return` value in the closure. An `async fn` of the file or an `AsyncFn*` parameter that the value
awaits, also behind a [future wrapper](#future-wrappers), is read by its declared output, as in
`|| async move { self.hook().await }` or `|| Box::pin(self.hook())`. A bullet for such a call is
stale, also in a closure that the fn doesn't run, such as the `make_context` of
`ids.iter().map(|id| make_context(*id))`. The fn's own tail and `?` sites aren't closure values, so
a call there is forwarded whatever the file declares, and so is a call under an error adaptor.

A return type that may be a `Result` keeps the call an exit: a path whose last segment ends with
`Result`, an `Option<..>`, an `impl Trait`, a type parameter, as in `fn get(&self) -> V` of
`impl<V> Cache<V>` or `load: impl Fn() -> Output`, an alias that the file declares with `type` or
imports with `use .. as ..`, a type that mentions a `Result` anywhere, such as
`BoxFuture<'_, Result<..>>`, `_`, a qualified path such as `T::Output`, and `Self` in a trait or in
an impl of a type whose name ends with `Result`. So is a call whose value the closure awaits, unless
it calls an `async fn`, an `AsyncFn*` parameter or a fn that returns `impl Future<Output = ..>`. A
call that may call several fns of the file, such as two `#[cfg(..)]` variants of a fn, keeps being
an exit unless all of them are declared to return no `Result`. Trait methods and trait impl
methods are never read this way, since an inherent fn of another file may be the one called. A
call of a fn of another file, a method on another receiver, such as `other.hook_context(id)`, and
a macro can't be read at all. Besides the spelling of a constructor above, the rule assumes no
naming convention: `Type::new(..)`, `Type::default()` and other constructor fns are calls like any
other.

A closure that declares a return type that isn't a `Result`, such as
`|| -> HookContext { HookContext::job(job_id) }`, has no exits, so it isn't unwrapped, and a bullet
for its value call or a `return` value is stale. The same holds for such a `let` closure passed or
called by name. Rustfmt keeps the form, and clippy, with `-D clippy::all`, `-D clippy::pedantic`
and `-D clippy::nursery`, accepts it. A closure that declares a `Result`, a type that may be one, as
above, or `_` keeps its exits, and one that declares an `Option<..>` isn't unwrapped, as before.

When the value of an unwrapped closure is a call whose return type the rule can't read, the closure
may or may not fail, and the finding offers both remedies, at the call:

```rust
impl Jcb {
    fn hook_context(&self, id: u64) -> HookContext {
        HookContext::task(id)
    }

    /// Hits the hook.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Hooks::hit`]'s errors.
    async fn hit(&self, id: u64) -> Result<(), Error> {
        Ok(self.hooks.hit(|| self.hook_context(id)).await?)
    }

    /// Registers the job.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Hooks::hit`]'s errors.
    async fn register(&self, job_id: u64) -> Result<(), Error> {
        Ok(self.hooks.hit(|| HookContext::job(job_id)).await?)
    }
}
```

```console
$ yscope-linter example.rs
example.rs:25:61: DOC002 errors-doc: can't tell whether `HookContext::job` can fail: add "* [`HookContext::job`]'s errors." if it can, or declare the closure's return type, as in `|..| -> T { .. }`, if it can't
```

`hit` needs no bullet for `hook_context`, which the file declares to return a `HookContext`.
`HookContext::job` is declared in another crate, so `register` either documents it with
``* [`HookContext::job`]'s errors.`` or declares the closure's return type, after which a bullet
for the call is stale:

```rust
/// Registers the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Hooks::hit`]'s errors.
/// * [`HookContext::job`]'s errors.
async fn register(hooks: &Hooks, job_id: u64) -> Result<(), Error> {
    hooks
        .hit(|| -> HookContext { HookContext::job(job_id) })
        .await
}
```

```console
$ yscope-linter example.rs
example.rs:8:1: DOC002 errors-doc: "[`HookContext::job`]'s errors" names a function whose errors `register` never forwards
```

The finding asks for the annotation only when all of these hold: the closure is unwrapped, its
value is a call or a macro whose return type the rule can't read, no bullet documents that call,
and the closure declares no return type. A bullet for the call settles it without the annotation,
as it settles any call. The suggested bullet takes the `as` clause of the outer call's adaptor, as
in ``* [`XClient::new`]'s errors, as [`Error::Retry`].`` for
`retry(|| XClient::new(addr)).map_err(Error::Retry)?`. A closure that visibly returns a `Result`,
through a `?` of its own, an `Ok(..)` or `Err(..)` branch, or a value under an error adaptor such as
`.map_err(..)`, `.context(..)`, `.and_then(..)` or `.ok_or(..)`, gets the ordinary finding, as do an
async block and a closure whose body is one, which can't declare the return type of their value,
and a call that is also an exit of the fn elsewhere.

A closure that only calls a fn path with its own arguments, such as
`|channel| { XClient::new(channel) }`, can also be passed as the path itself,
`ConnectionPool::connect(endpoint, XClient::new)`, as clippy's `redundant_closure` suggests. A fn
path passed by name is no callee, so it needs no bullet, as
[Closures passed to a call](#closures-passed-to-a-call) describes.

### Spawned tasks

Awaiting a spawned task gives two errors: the join error, when the task panics or is cancelled, and
the task's own error. When the rule traces the handle back to its spawn call in the same fn, both
are attributed by fixed rules:

* **The join error** is documented under `Returned directly`, with a head fixed by the spawn fn, and
  with an `as` clause when the fn maps it explicitly:

  | Spawn fn | Failure of the task | Head |
  | --- | --- | --- |
  | `tokio::spawn`, `tokio::task::spawn_blocking` | `handle.await` | ``[`tokio::task::JoinError`]`` |
  | `std::thread::spawn` | `handle.join()` | ``[`std::thread::Result`]`` |

  For a thread, the error is a panic payload, `Box<dyn Any + Send>`, which can't be linked, so the
  head is the `std::thread::Result` alias that `join` returns. A `From` conversion of the file
  doesn't respell the head. The spawn fn has no errors of its own, so a bullet for it, such as
  ``[`tokio::spawn`]'s errors.``, is stale.
* **The task's own error** leaves the fn at the outer `?` of `handle.await??`, or as the value of a
  tail `handle.await?`, and is forwarded from what the task runs. It also leaves as the value of a
  traced join under `.expect(..)` or `.unwrap()`, such as a tail `handle.join().expect(..)` or
  `tokio::spawn(..).await.unwrap()?`, where the join error panics and needs no bullet, and as a
  variable that a `let` binds to such a value or to `handle.await?`, as in
  `let result = handle.await.expect(..); result`. What the task runs is documented by kind: a call,
  such as `spawn(run_indexer(cfg))`, forwards `run_indexer`, and so does a variable bound to a call,
  or a fn path that is qualified, that names a callable parameter, or that names a free fn of the
  file in scope, as [Helpers](#helpers) describes, such as `spawn_blocking(compute)` with a
  `compute` of the file. A closure or an async block, such as `spawn(async move { .. })` or
  `spawn_blocking(move || ..)`, is unwrapped like one that runs in place: its exits are documented
  in the fn's subsections. The [future wrappers](#future-wrappers) around what the task runs don't
  count, so `spawn(run_indexer(cfg).in_current_span())` forwards `run_indexer` too. A task that runs
  anything else, such as a field, an imported fn named by an unqualified path, a fn of a nested
  module or a local binding, or a closure or an async block inside a macro's arguments, as in
  `spawn(pin!(async { .. }))`, is an opaque site.
* **Traceable** means: the spawn fn or method is called with one argument, the call is the awaited
  or joined expression itself, as in `tokio::spawn(..).await`, or is bound with `let` and awaited or
  joined in the same fn, also through a reference, as in `(&mut handle).await`, and the `.await` or
  `.join()` is in a return position, also under error adaptors, as in
  `handle.await.map_err(Error::Join)??`. An awaited handle may also be behind a [future
  wrapper](#future-wrappers), as in `Box::pin(tokio::spawn(..)).await??`,
  `let handle = Box::pin(tokio::spawn(..)); handle.await??` or, under the handle's own name,
  `let handle = Box::pin(handle);`. The handle may also be the future of a timeout,
  `timeout(d, handle)` or `timeout_at(..)`, awaited or run by `block_on(..)`, also under
  `.map_err(..)`, `.inspect(..)`, `.inspect_err(..)` or a one-argument `.context(..)`, or under
  `.expect(..)` or `.unwrap()`. In `timeout(d, handle).await???`, the first `?` forwards `timeout`,
  the second returns the join error, and the third forwards what the task runs.

```rust
/// Uploads the job in a task.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`tokio::task::JoinError`] if the task panics.
///
/// ## Forwarded from calls
///
/// * [`upload`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    let handle = tokio::spawn(async move { upload(job).await });
    handle.await.map_err(Error::Join)??;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: `run` returns [`tokio::task::JoinError`] directly, mapped into [`Error::Join`], but its bullet has no `as` clause; write "* [`tokio::task::JoinError`], as [`Error::Join`], if ..."
```

The fix is ``* [`tokio::task::JoinError`], as [`Error::Join`], if the task panics.``. A head that
names the mapping's target, such as ``[`Error::Join`] if the task panics.``, is reported with the
same suggestion.

Under a timeout, the spawn fn still has no errors of its own:

```rust
/// Runs the work in a task within the deadline.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`timeout`]'s errors.
/// * [`tokio::spawn`]'s errors.
async fn run(deadline: Duration) -> anyhow::Result<()> {
    let handle = tokio::spawn(work());
    timeout(deadline, handle).await???;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:8:1: DOC002 errors-doc: "[`tokio::spawn`]'s errors" names a function whose errors `run` never forwards
example.rs:11:37: DOC002 errors-doc: `run` returns [`tokio::task::JoinError`] directly, but `Returned directly` has no bullet for it; add "* [`tokio::task::JoinError`] if ..."
example.rs:11:38: DOC002 errors-doc: `run` forwards errors from `work`, but `Forwarded from calls` has no bullet for it; add "* [`work`]'s errors."
```

A task's result bound with `let` forwards what the task runs where it leaves:

```rust
/// Loads the record in a task.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`check`]'s errors.
async fn load_in_task() -> Result<Record, Error> {
    check()?;
    let handle = tokio::spawn(async move { load().await });
    let result = handle.await.expect("the task doesn't panic");
    result
}
```

```console
$ yscope-linter example.rs
example.rs:10:44: DOC002 errors-doc: `load_in_task` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
```

A handle that the rule can't trace stays an opaque site, as do the join error and the task's error
it carries: a handle that the fn receives as a parameter or reads from a field, an item of a
collection, the result of a `JoinSet`'s `join_next()`, and the handle of a spawn call with several
arguments. So does the `Ok(r)` of a `match` or an `if let` on a timeout of a handle, as in
`match timeout(d, handle).await { Ok(r) => r?, .. }`, whose `r` is the join result.

### Future wrappers

A future wrapper turns a future into another one with the same output. These are the wrappers, also
nested in any order, as in `Box::pin(x.boxed())`:

* `Box::pin(x)` and `Box::new(x)`;
* `pin!(x)`, `std::pin::pin!(x)` and `core::pin::pin!(x)`;
* `x.boxed()` and `x.boxed_local()`;
* `x.instrument(..)`, `x.in_current_span()`, `x.with_subscriber(..)` and
  `x.with_current_subscriber()`.

A wrapped future is the future `x` it wraps, so a wrapper is never a callee: it adds no errors, and
a bullet for it, such as ``[`Box::pin`]'s errors.``, is stale. This holds wherever the rule meets a
future:

* awaited, as in `Box::pin(call()).await?` or a tail `call().boxed().await`;
* under an error adaptor, before or after the `.await`, as in `Box::pin(call()).await.context(..)?`;
* bound with `let` and awaited later, as in `let f = Box::pin(call()); f.await?`, also when the
  wrapper takes the name's own binding, as in `let f = call(); let f = std::pin::pin!(f);`, or
  when the awaited value is bound, as in `let r = Box::pin(call()).await; r?`;
* around `timeout(..)`, as in `Box::pin(timeout(d, call())).await??`, whose inner `?` forwards
  `call` as without the wrapper;
* around an async block that a closure returns, as in `let c = || Box::pin(async { .. });`, so
  `c().await?` is classified as for `|| async { .. }`;
* as the value of a closure whose call the fn runs in one of these ways, as in
  `let c = || call().boxed(); c().await?`, `let f = c(); f.await?`, `tokio::spawn(c())` or
  `(|| Box::pin(call()))().await?`;
* in a `match` or an `if let` on the awaited value that passes the error on, as in
  `match Box::pin(call()).await { Err(e) => Err(e), .. }`;
* among the futures of `try_join!(..)`, `timeout(..)` and `block_on(..)`, and the futures that a
  closure produces for `try_join_all(..)` or `join_all(..)`, after `.buffered(..)` or
  `.buffer_unordered(..)`, or for a stream's `.then(..)`, `.and_then(..)` or
  `.try_for_each_concurrent(..)`;
* around an async block passed to a call, as [Closures passed to a
  call](#closures-passed-to-a-call) describes;
* around what a spawned task runs, and around an awaited task handle, as [Spawned
  tasks](#spawned-tasks) describes, so `Box::pin(tokio::spawn(run())).await??` is a traced task.

A type may have a method that shares a wrapper method's name, so `.boxed()`, `.boxed_local()` and
the tracing wrappers are wrappers only around a future that the fn runs in one of these ways.
Anywhere else, such as at a `?` that nothing awaits, the call is a call of the method:
`self.builder().boxed()?` forwards `boxed`, as `let s = self.builder().boxed(); s?` does, while
`let f = call().boxed(); f.await?` forwards `call`. A call on `self`, such as
`self.instrument(job).await?`, is a call of the fn's own method even where the fn runs it, so a
bullet such as ``[`Self::instrument`]'s errors.`` documents it. `Box::pin(..)`, `Box::new(..)` and
`pin!(..)` are wrappers everywhere.

```rust
/// Prepares the children.
///
/// # Returns
///
/// The prepared children on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Box::pin`]'s errors.
pub async fn prepare(submission: Submission) -> Result<Vec<PreparedChild>, Error> {
    let mut children = Vec::new();
    let prepared_child_future = Box::pin(PreparedChild::create(submission));
    children.push(prepared_child_future.await?);
    let checked = Box::pin(check(&children)).await.map_err(Error::Check);
    checked?;
    Ok(children)
}
```

```console
$ yscope-linter example.rs
example.rs:11:1: DOC002 errors-doc: "[`Box::pin`]'s errors" names a function whose errors `prepare` never forwards
example.rs:15:46: DOC002 errors-doc: `prepare` forwards errors from `PreparedChild::create`, but `Forwarded from calls` has no bullet for it; add "* [`PreparedChild::create`]'s errors."
example.rs:17:12: DOC002 errors-doc: `prepare` maps errors from `check` into [`Error::Check`], but `Forwarded from calls` has no bullet for it; add "* [`check`]'s errors, as [`Error::Check`]."
```

The fix replaces the `Box::pin` bullet with ``* [`PreparedChild::create`]'s errors.`` and
``* [`check`]'s errors, as [`Error::Check`].``: an adaptor maps the wrapped future's errors as it
maps the call without the wrapper, so the bullet takes the same `as` clause, also when the adaptor
is inside the wrapper, as in `Box::pin(check(&children).map_err(Error::Check)).await?`.

What the wrapped future is decides what the wrapper forwards:

* A call or a macro forwards its callee, as without the wrapper.
* A binding of a call forwards the call, as in `let f = load(); Box::pin(f).await?`.
* A callable parameter forwards the parameter, as `fut.await?` does, so `Box::pin(fut).await?` with
  `fut: impl Future<Output = Result<..>>` forwards `fut`.
* An async block awaited directly runs in place, as `async { .. }.await` does, so
  `Box::pin(async { .. }).await?` needs bullets for the block's calls and errors, and none for
  `Box::pin`.
* Anything else is an [opaque site](#opaque-sites): a parameter that isn't callable, a field or a
  binding of a value, as in `Box::pin(self.fut).await?` or `let f = Box::pin(fut); f.await?`, an
  async block bound with `let`, as in `let f = Box::pin(async { .. }); f.await?`, as
  `let f = async { .. }; f.await?` is, and the bound awaited value of a wrapped binding, as in
  `let f = load(); let r = Box::pin(f).await; r?`, as `let r = f.await; r?` is.

A wrapper around a closure, as `Box::new(..)` is in `retry(Box::new(|| ping()))`,
`spawn_blocking(Box::new(|| compute()))` or `let c = Box::new(|| load()); c()?`, boxes a callable
that runs as the closure does, so the closure is unwrapped as without the wrapper, passed to a call,
run by a task or bound with `let` and then called or passed by name, unless the wrapper is
`pin!(..)`, whose argument is in a macro body. A boxed call of the fn itself, such as
`Box::pin(self.walk(child)).await?` in `walk`, is [recursion](#recursion), and needs no bullet.
`tokio::pin!(f);` is a statement that pins `f` under its own name, so `f` stays the binding it was.

### Opaque sites

Some errors leave the fn from a source the rule can't name. Each place where one does is an opaque
site:

* `?` on a variable or a field, such as `self.pending?`, or on an index or a dereference, also
  behind a [future wrapper](#future-wrappers), such as `Box::pin(self.fut).await?`.
* An awaited task handle that the rule can't trace to its spawn call, as [Spawned
  tasks](#spawned-tasks) lists, such as the `handle` parameter of `handle.await?`.
* The outer `?` of `x??`, except for `timeout(..)`, also run by `block_on(..)`, and a traced task,
  and a returned `x?`, such as a tail `result.map_err(Error::Join)?` or `return outer()?;`, whose
  value is the `Result` inside `x`. A returned `Err(..)?` is none, since its `?` always returns the
  error.
* A future of `try_join!` that isn't a call, a macro or an async block, and a `select!` or a
  `try_join!` at a `?` whose arguments the rule can't parse.
* A `?` inside a macro whose arguments the rule can't parse, such as
  `tracing::info!(id = ?id, "{}", load()?)`.
* `Err(e)` of a value, such as `Err(error)` or `Err(error.into())`, other than an operator
  expression that builds the fn's error, as [What builds an error](#what-builds-an-error) describes,
  and a call whose callee can't be named, such as `(self.callback)(..)?`.
* `.map_err(f)`, `.context(..)` or `.ok_or_else(f)` on a value, where the rule can't resolve what it
  builds. A callable parameter or a fn of another file named in `.ok_or_else(f)` builds its error,
  as [Builders the rule can't read](#builders-the-rule-cant-read) describes, so it is no site.

These need no bullet under `Returned directly` or `Forwarded from calls`: their errors go under
[`Forwarded from values`](#forwarded-from-values). Each site is reported by
[`errors-doc-opaque`](errors-doc-opaque.md), which a reviewer answers by confirming the site with a
statement-level `allow` once its errors are documented, also in closures and async blocks. A
confirmed site at the fn's own depth makes `errors-doc-opaque` require the subsection.

Opaque sites keep no bullet under `Returned directly` or `Forwarded from calls`, so the [reverse
checks](#the-reverse-checks) report a bullet for an error that leaves the fn only through such a
site. The errors of a task whose handle the fn receives as a parameter or a field, and those of the
futures of `select!` arms and of `tokio::join!(..)`, reach the fn as values: the body forwards none
of these calls, so their callees' bullets are stale, and their errors go under
`## Forwarded from values`. Attributing the bindings of `select!` arms and the outputs of
`tokio::join!(..)` to their futures is a later change, which may move those bullets back under
`## Forwarded from calls`.

`Ok` and `Some` passed as a callable whose value a method may return, such as the `Ok` of
`o.map_or_else(|| Err(Error::A), Ok)` or of `call().and_then(Ok)`, build no error, so they are no
opaque sites, and neither is a binding of a value that is always `Ok(..)`, as [What
forwards](#what-forwards) describes.

A literal or a message built in place, such as `Err(())`, `Err(format!(..))` or
`Err("closed".to_owned())`, is no opaque site: its source is the site itself, and there is no error
to name. Neither is a `?` in a quasi-quoting macro such as `quote!`, whose `#f(input)?` is code that
the macro builds.

### Pass-through helpers

A helper of the same file may classify the error it is given and hand it back unchanged. In this
example, `classify` returns its `error` parameter unless the error is too large, so
`Err(classify(error))` forwards `insert`, and returns `Error::PayloadRejected` directly:

```rust
fn classify(error: Error) -> Error {
    let Error::Sql(error) = error else {
        return error;
    };
    if is_too_large(&error) {
        return Error::PayloadRejected(error);
    }
    Error::Sql(error)
}

/// Inserts a row.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::PayloadRejected`] if the row is too large.
fn insert_row(row: Row) -> Result<(), Error> {
    match insert(row) {
        Ok(()) => Ok(()),
        Err(error) => Err(classify(error)),
    }
}
```

```console
$ yscope-linter example.rs
example.rs:19:11: DOC002 errors-doc: `insert_row` forwards errors from `insert`, but `Forwarded from calls` has no bullet for it; add "* [`insert`]'s errors."
```

The rule treats a fn as a pass-through helper only when all of these hold, so it never has to guess:

* **Location:** as for an [error-building helper](#helpers), a free fn of the same file in scope for
  an unqualified name, or an inherent fn of the fn's own type called as `Self::name(..)` or by the
  type's own name.
* **Signature:** it isn't `async`, generic over a constant or generic in its return type, and
  exactly one parameter's type is spelled exactly like its return type, as in
  `fn name(error: E, ..) -> E`, where `E` is a type path, not a `Result`, an `Option`, a `Box`, a
  reference or `impl Trait`. Other parameters are allowed and aren't errors.
* **Body:** each of its tail and `return` values, through blocks, `if` and `match`, is either the
  error parameter unchanged or an error it builds, and at least one is the parameter. The parameter
  counts also when `let alias = error;` or a catch-all arm of a `match` on it, such as
  `other => other`, binds it, and when it is rebuilt in the variant that a `let`-`else` destructured
  it with, such as the `Error::Sql(error)` above. A converted parameter, such as `error.into()`, and
  a call of another helper don't count, and neither does the parameter's name where another binding
  of it is in scope: a `let` of another value, such as
  `let error = Error::Wrapped(Box::new(error));`, also in an inner block, or the pattern of an
  `if let`, a `while let`, a `for` loop or a `match` arm, other than a catch-all arm of a `match` on
  the name itself. A `mut` binding of the parameter doesn't count either, since it may be assigned
  or changed before it is returned: a `mut error` parameter, as in
  `fn classify(mut error: Error) -> Error { .. error = Error::Other; error }`, a `let mut alias`, or
  a `mut` field of a destructuring or arm.
* **Call site:** the helper is applied to the callee's error as `Err(name(e))` in an `Err(e)` arm of
  a `match` or an `if let` on the call, as `.map_err(name)` if it has no other parameter, or as
  `.map_err(|e| name(e, ..))` where `e` isn't a `mut` binding and no `let` of the closure's body
  binds it again.

A helper that fails any of these is a mapper of the call, whose targets are counted as [The `as`
clause](#the-as-clause) describes: each error it builds, and its parameter passed on or converted,
as one target the rule can't name. With one target, the call's bullet takes it as its `as` clause,
and with more, as for a helper that builds an error and passes the parameter on, none. An unresolved
mapper's bullet needs an `as` clause with one link. An `async` helper, a `self.` method, a helper
given the error of a `let`-`else`, and a helper whose parameter isn't typed like its return type,
such as `fn wrap(error: sqlx::Error) -> Error`, are mappers:

```rust
async fn classify(error: Error) -> Error {
    if is_too_large(&error) {
        return Error::PayloadRejected;
    }
    error
}

/// Inserts a row.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`insert`]'s errors, as [`Error::PayloadRejected`].
async fn insert_row(row: Row) -> Result<(), Error> {
    match insert(row) {
        Ok(()) => Ok(()),
        Err(error) => Err(classify(error).await),
    }
}
```

```console
$ yscope-linter example.rs
example.rs:14:1: DOC002 errors-doc: `insert_row` forwards errors from `insert` in more than one way (mapped into [`Error::PayloadRejected`] and mapped another way), which takes no `as` clause, but its bullet says ", as [`Error::PayloadRejected`]"; write "* [`insert`]'s errors."
```

The bullet without `as` documents the call, and the free text may say that `classify` maps the
errors of large rows into ``[`Error::PayloadRejected`]``.

### Recursion

A call of the fn itself forwards nothing, so it needs no bullet. A bullet for it is stale.

In a trait impl method, a call of the method's own name through `Self::`, the impl's type or `self.`
calls the type's inherent fn of that name if the type has one, since Rust looks up inherent fns
before trait methods. Delegating a trait method to an inherent fn of the same name is common:

* If the file has an inherent impl of the type with a fn of that name, the call forwards that fn and
  needs a bullet.
* Otherwise the inherent fn may be in another file, so the bullet is optional: a bullet for it isn't
  stale, and a missing bullet isn't reported.

A call through the trait's name, such as `Submitter::submit(self)` or
`<Self as Submitter>::submit(self)`, is always recursion.

```rust
impl Client {
    fn submit(&self) -> Result<(), Error> {
        self.channel.send()
    }
}

impl Submitter for Client {
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::Closed`] if the client is closed.
    fn submit(&self) -> Result<(), Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        Self::submit(self)
    }
}
```

```console
$ yscope-linter example.rs
example.rs:17:15: DOC002 errors-doc: `submit` forwards errors from `Self::submit`, but `Forwarded from calls` has no bullet for it; add "* [`Self::submit`]'s errors."
```

Without the inherent impl of `Client` in the file, the fn passes, with or without a bullet for
`Client::submit`.

The same holds for the call in a closure that runs in place, such as
`std::thread::scope(|_| Self::submit(self))`, and under a conversion, such as
`.map_err(Into::into)`. Under `.context(..)`, `.with_context(..)` or a `.map_err(..)` that builds
errors, the mapped errors leave the fn whether or not the call is recursion. So the fn needs a
bullet with the mapping, as in [The `as` clause](#the-as-clause).

## How calls and errors are matched to bullets

Each side is reduced to a path of identifiers before matching:

* Generic arguments and a trailing `()` are dropped. A trailing `!` is kept, so a macro and a fn of
  the same name never match.
* A leading `::`, `crate`, `self` and `super` are dropped. A path that started with `::`, `crate`
  or `super` is rooted.
* `<T as Trait>::f` becomes `Trait::f`.
* A qualifier that is a type parameter of the fn or its impl, such as `T` in `T::new`, is dropped.

### Calls

A call's path and the path of a bullet under `Forwarded from calls`, or of a head that names a
function, are resolved through the names in scope: the `use` items and the items of the fn's body,
then those of the fn's module, then those of each enclosing module that the module inside it
imports with `use super::*;`:

* A path whose first segment a `use` item imports is the imported path followed by the rest. Under
  `use spider_core::JobState;`, `JobState::try_from` is `spider_core::JobState::try_from`, and
  under `use spider_core::JobState as CoreState;`, so is `CoreState::try_from`.
* A path whose first segment the module declares, such as a fn, a type, a trait or a module, names
  the module's item.
* A rooted path is taken as written.
* `Self::f`, and a path through the impl's self type or the implemented or enclosing trait, such as
  `Store::f` in `impl Store` or `Loader::f` in `impl Loader for Store`, names the fn `f` of the fn's
  own type.
* Any other path is unresolved: a name from a glob import other than `use super::*;` or from the
  prelude, a type parameter, an associated type, a macro, and a name that two items or imports bind
  differently.

How a bullet must name a call depends on how the call names its callee:

| Call | Bullet |
| ---- | ------ |
| A path that resolves, such as `JobState::try_from(raw)`, or `load(id)` of a same-file `fn load` | A path that resolves to the same full path, such as ``[`JobState::try_from`]`` or ``[`spider_core::JobState::try_from`]``, and ``[`load`]``. |
| `Self::f(..)`, a path through the own type or trait, or `self.f()` of a method that the file defines for the fn's own type | ``[`Self::f`]``, or the path of the type or the trait, such as ``[`Store::f`]``. |
| `self.f()` of a method that the file doesn't define for the fn's own type, such as one reached through `Deref` or a trait of another file | Any qualified bullet, such as ``[`Inner::f`]``. The findings suggest ``[`Self::f`]``. |
| A method call on another receiver, such as `self.store.load(id)`, and the last method of a chain | Any qualified bullet, such as ``[`Store::load`]``. The receiver's type is unknown, so the qualifier isn't checked. |
| A path that doesn't resolve, a path through a type parameter, a callable parameter or a local binding | The same last segment and, if the call is qualified, a qualified bullet with the same second-to-last segment, or both names of `Self`. |

The callable of a `returned from` clause is matched in the same way: a link with the call of a fn,
as a call bullet is, and a code span with a callable parameter of the same name. A link never names
a parameter, and a code span names a fn only to be told to link it.

Two full paths are equal when they are the same path. The linter doesn't know the file's own module
path, so a rooted path is also equal to a path that is relative to the module, when it ends with
that path and the segments before it are module names in snake case. A path is relative when it
names an item that the module declares, or when it is imported by a `use` item that starts with
`self`, `super` or a module that the module declares. So ``[`crate::store::load`]`` documents
`load(id)` of a same-file `fn load`, and ``[`crate::db::storage::Storage::load`]`` documents
`Storage::load(id)` under `use super::storage::Storage;`. An unresolved bullet is taken as written,
so ``[`spider_core::JobState::try_from`]`` documents a call that `use spider_core::JobState;`
resolves.

So:

* ``[`load`]`` documents only a free fn `load`, one that the module declares or that a `use` item
  imports, and an unresolved one-segment call, never `Storage::load(id)`, `Self::load(id)`,
  `self.load(id)` or `self.store.load(id)`.
* ``[`other::JobState::try_from`]`` documents neither `storage::JobState::try_from(raw)` nor
  `JobState::try_from(raw)`.
* Another path to a re-exported item, such as ``[`spider_core::types::JobState::try_from`]`` for
  `JobState::try_from(raw)` under `use spider_core::JobState;`, is stale.
* In a method chain such as `collection.find(filter).with_options(options).await?`, the last method
  and the earlier methods of the chain all match a qualified bullet. The call at the root of the
  chain doesn't.

```rust
use spider_core::JobState;

use crate::storage;

/// Converts a raw state.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`JobState::try_from`]'s errors, as [`ClientError::Transport`].
fn convert(raw: i32) -> Result<JobState, ClientError> {
    let proto_state = storage::JobState::try_from(raw)
        .map_err(|error| ClientError::Transport(error.to_string()))?;
    JobState::try_from(proto_state).map_err(|error| ClientError::Transport(error.to_string()))
}
```

```console
$ yscope-linter example.rs
example.rs:14:68: DOC002 errors-doc: `convert` maps errors from `storage::JobState::try_from` into [`ClientError::Transport`], but `Forwarded from calls` has no bullet for it; add "* [`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`]."
```

The fix is ``[`storage::JobState::try_from`]'s errors, as [`ClientError::Transport`].``, or the
same with `crate::storage::JobState::try_from`.

A call of the fn's own type needs a bullet that names that type:

```rust
impl Store {
    /// Reloads an entry.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`load`]'s errors.
    fn reload(&self, id: u64) -> Result<(), Error> {
        Self::load(id)
    }

    /// Refreshes an entry.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`load`]'s errors.
    fn refresh(&self, id: u64) -> Result<(), Error> {
        self.load(id)
    }
}
```

```console
$ yscope-linter example.rs
example.rs:8:5: DOC002 errors-doc: "[`load`]'s errors" names a function whose errors `reload` never forwards; if it documents a call that `reload` spells differently, write [`Self::load`]
example.rs:10:15: DOC002 errors-doc: `reload` forwards errors from `Self::load`, but `Forwarded from calls` has no bullet for it; add "* [`Self::load`]'s errors."
example.rs:19:5: DOC002 errors-doc: "[`load`]'s errors" names a function whose errors `refresh` never forwards; if it documents a call that `refresh` spells differently, write [`Self::load`]
example.rs:21:14: DOC002 errors-doc: `refresh` forwards errors from `Self::load`, but `Forwarded from calls` has no bullet for it; add "* [`Self::load`]'s errors."
```

A method call on another receiver needs a qualified bullet, whose qualifier names the method's type
or trait:

```rust
impl Server {
    /// Reads an entry.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`load`]'s errors.
    fn read(&self, id: u64) -> Result<Entry, Error> {
        self.store.load(id)
    }
}
```

```console
$ yscope-linter example.rs
example.rs:8:5: DOC002 errors-doc: "[`load`]'s errors" names a function whose errors `read` never forwards; if it documents a call that `read` spells differently, write [`<type>::load`], with the method's type or trait in place of `<type>`
example.rs:10:20: DOC002 errors-doc: `read` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::load`]'s errors.", with the method's type or trait in place of `<type>`
```

A call that doesn't resolve is matched as written. Here `load_all` comes from a glob import,
`String` from the prelude and `T` is a type parameter, so ``[`storage::load_all`]`` and
``[`Parse::parse`]`` document their calls, while the one-segment ``[`from_utf8`]`` doesn't document
the qualified `String::from_utf8(bytes)`:

```rust
use crate::storage::*;

/// Decodes a frame.
///
/// # Type Parameters
///
/// * `T` - The type of the frame.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`storage::load_all`]'s errors.
/// * [`from_utf8`]'s errors.
/// * [`Parse::parse`]'s errors.
fn decode<T: Parse>(bytes: Vec<u8>) -> Result<T, Error> {
    load_all(&bytes)?;
    let text = String::from_utf8(bytes)?;
    T::parse(&text)
}
```

```console
$ yscope-linter example.rs
example.rs:14:1: DOC002 errors-doc: "[`from_utf8`]'s errors" names a function whose errors `decode` never forwards; if it documents a call that `decode` spells differently, write [`String::from_utf8`]
example.rs:18:40: DOC002 errors-doc: `decode` forwards errors from `String::from_utf8`, but `Forwarded from calls` has no bullet for it; add "* [`String::from_utf8`]'s errors."
```

A call through a different type than the bullet's is reported, both as missing and as stale:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Cache::load`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    Storage::load(job.id)?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: "[`Cache::load`]'s errors" names a function whose errors `run` never forwards; if it documents a call that `run` spells differently, write [`Storage::load`]
example.rs:9:26: DOC002 errors-doc: `run` forwards errors from `Storage::load`, but `Forwarded from calls` has no bullet for it; add "* [`Storage::load`]'s errors."
```

When no match exists, a second pass also accepts different qualifiers that the file links, for a
call written as a path or through a type parameter and a bullet, both qualified as written:

* A trait that the file declares or implements, or that a `use` item imports and the file never
  names again. This covers a trait imported only to call its methods.
* An alias, `type Y = X`. A rename, `use X as Y`, links no call, since a call's path is resolved
  through it.

```rust
use spider_utils::config::YamlConfig;

/// Loads the server config.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`YamlConfig::from_yaml_file`]'s errors.
fn load(path: &Path) -> Result<ServerConfig, Error> {
    ServerConfig::from_yaml_file(path)
}
```

Methods of `sqlx` query builders are qualified by the builder's type, and their bullets are matched
as unresolved paths. The builder fns are `query` and `query_with` (`Query`), `query_as` and
`query_as_with` (`QueryAs`), and `query_scalar` and `query_scalar_with` (`QueryScalar`). The type
passes through `.bind(..)` and `.persistent(..)`:

```rust
/// Counts the jobs.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::Query::fetch_one`]'s errors.
fn count(&self, id: u64) -> Result<i64, Error> {
    let count = sqlx::query_scalar(SQL).bind(id).fetch_one(&self.pool).await?;
    Ok(count)
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: "[`sqlx::query::Query::fetch_one`]'s errors" names a function whose errors `count` never forwards; if it documents a call that `count` spells differently, write [`QueryScalar::fetch_one`]
example.rs:9:77: DOC002 errors-doc: `count` forwards errors from `QueryScalar::fetch_one`, but `Forwarded from calls` has no bullet for it; add "* [`QueryScalar::fetch_one`]'s errors."
```

The fix is ``[`sqlx::query::QueryScalar::fetch_one`]'s errors.``

### Errors and `as` targets

The heads of `Returned directly` bullets, the targets of `as` clauses and the paths that the body
mentions aren't resolved through the file's `use` items. Two such paths match when both of these
hold:

* Their last segments are equal.
* If both have a qualifier, the second-to-last segment, the qualifiers are equal. `Self`, the impl's
  type and the implemented trait are equal to each other inside an impl.

When no match exists, a second pass also accepts different qualifiers that the file links, as for
calls, and also those of a rename, `use X as Y`.

Types are matched strictly. An error counts as already of a conversion's target type, an `as`
target counts as naming that type or one of its variants, and an `as` target counts as naming
`anyhow::Error`, only when both paths name the same type: after a one-segment name that the file
doesn't declare is resolved through the file's `use` items, both are unqualified or both have the
same qualifier. So `db::Error::Corrupted` converted into a local `Error` needs its `as` clause,
``, as [`db::Error`]`` doesn't document that conversion, and ``, as [`Error`]`` doesn't document a
mapping into `anyhow::Error` outside an [`anyhow` fn](#anyhow-fns).

```rust
use anyhow::Context;

/// Runs the job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`db::Error::Corrupted`], as [`db::Error`], if the DB is corrupted.
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors, as [`Error`].
pub fn run(db: &Db) -> Result<(), Error> {
    if db.is_corrupted() {
        return Err(db::Error::Corrupted.into());
    }
    load().context("failed to load")
}
```

```console
$ yscope-linter example.rs
example.rs:9:1: DOC002 errors-doc: `run` returns [`db::Error::Corrupted`] directly, converted into [`Error`], but its bullet says ", as [`db::Error`]"; write "* [`db::Error::Corrupted`], as [`Error`], if ..."
example.rs:13:1: DOC002 errors-doc: `run` wraps errors from `load` in an [`anyhow::Error`], but its bullet says ", as [`Error`]"; write "* [`load`]'s errors, as [`anyhow::Error`]."
```

## The reverse checks

The section must not document what the body doesn't do. These checks apply to the bullets of
`Returned directly` and `Forwarded from calls`, never to prose or to `Forwarded from values`. A
bullet with a format finding, or in the wrong subsection, gets no other finding.

### Stale `Returned directly` bullets

A bullet under `Returned directly` is stale when its head names no error that the body builds, and
the body writes what it names nowhere that could be the fn's error:

```rust
/// Inserts the job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::Conflict`] if the job already exists.
///
/// ## Forwarded from calls
///
/// * [`Store::insert`]'s errors.
fn insert(&self, job: Job) -> Result<(), Error> {
    self.store.insert(&job)?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: [`Error::Conflict`] is documented under `Returned directly`, but `insert` never returns it directly; remove the bullet, or document the call that returns it under `Forwarded from calls`
```

The rule reads syntax, so it can't follow every error to a return. A path that the body writes
where its value could still leave the fn as the error keeps a head that names it, such as an `Err`
that the body assigns and returns later, a `break` value, an error that the body hands to a call, to
a carrier such as `ControlFlow::Break(..)` or to a macro the rule doesn't parse, and an error built
in a closure whose result a chain returns. A head that names a type is kept by a path under it, so
``[`syn::Error`]`` is kept by a `syn::Error::new_spanned(..)` that the body hands to a call.

A path written as data of an error that the fn builds keeps nothing. An error the fn builds is one
it returns directly, as [What builds an error](#what-builds-an-error) lists them, or one that it
maps a call's or a join error into. Its head is its outermost constructor, and the values in the
arguments and fields of that constructor, and of the constructors inside them, are its data, read
the way the error itself is read: through conversions, references, `Ok`, `Some` and `Err`, an
argument-less `.clone()`, and the tails of blocks, `if` branches and `match` arms. A head that names
only such data is reported with the error it is part of:

```rust
/// Loads the state.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Outer::State`] if the state is missing.
/// * [`Inner::Missing`] if the state is missing.
pub fn load(empty: bool) -> Result<(), Outer> {
    if empty {
        return Err(Outer::State(Inner::Missing));
    }
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:8:1: DOC002 errors-doc: [`Inner::Missing`] names data of [`Outer::State`], which is the head of the error that `load` builds; remove the bullet
```

The free text of the error's bullet may name the data instead, as in
``* [`Outer::State`] if the state is missing, with [`Inner::Missing`] as its cause.``

A path is data only where its value is the constructor's argument or field. A helper or method
call, a macro, a closure, an async block, `?`, `return`, an operator or a block's statements end the
data, and a path written there, or anywhere else in the body, still keeps the head, as does data of
a constructor that isn't an error the fn builds, such as the `Poll::Ready(..)` of
`Poll::Ready(Err(Inner::Missing))`. A constructor is matched by its spelling, not by where it's
written: once the fn builds an `Outer::State` error, the data of every `Outer::State(..)` in the
body is that error's data, even the one of `stash(Outer::State(Inner::Missing))`.

A head is never stale in these cases:

* It names the fn's own error type, such as `Error` in a `Result<T, Error>` fn, or `anyhow::Error`
  in an [`anyhow` fn](#anyhow-fns).

Neither an opaque site nor a mapper the rule can't resolve keeps a head. What a mapper the rule
can't resolve builds goes in the `as` clause of its call's bullet, such as
``* [`send`]'s errors, as [`Status`].`` for `send().map_err(to_status)?`, and the call still needs
that bullet. An error that leaves the fn through an opaque site goes under [`Forwarded from
values`](#forwarded-from-values): beside an opaque site at the fn's own depth, the finding says that
the bullet may move there.

A variant that a call's error is mapped into, such as the `X::InvalidId` of `.map_err(X::from)`, is
documented by the call's bullet with an `as` clause, not by a head: a head for it is stale. So is a
head for an error that a mapper spells, such as the `Error::Sql` of `.map_err(Error::Sql)`, when the
call has its bullet: the finding names the bullet that documents it. Without the call's bullet, the
head is in the [wrong place](#wrong-placement).

A head that names a function the body forwards, such as ``[`load`] if loading fails``, is never an
error. Next to the call's bullet it is reported for removal; without it, it is in the wrong place.

A bullet with a `returned from` clause is stale when the body returns no error that the callable it
names builds, as [Builders the rule can't read](#builders-the-rule-cant-read) describes, unless the
callable builds an error in a closure or an async block that isn't the fn's own, such as a task's.
A clause that names a same-file fn or a `let` closure is stale too, since the variant it builds is
named instead. A clause that names another callable than the one that builds an otherwise
undocumented error is reported once, with the bullet to write.

```rust
/// Takes a connection.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::Closed`] if the pool is closed.
/// * [`Error`] returned from `on_missing` if the pool is empty.
pub fn take(is_closed: bool, on_missing: impl Fn() -> Error) -> Result<(), Error> {
    if is_closed {
        return Err(Error::Closed);
    }
    drop(on_missing);
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:8:1: DOC002 errors-doc: "[`Error`] returned from `on_missing`" names `on_missing` as the builder of an error, but `take` returns no error that `on_missing` builds; remove the bullet, or, for a fn of this file or a `let` closure, name the variant it builds
```

### Bullets that document nothing

A callee takes one bullet, so a second bullet for it, spelled the same or another way that the
file resolves to the same path, is reported for removal whatever its `as` clause, and the finding
names the one bullet that documents the callee. A second bullet for a stale callee is reported only
as a second bullet:

```rust
/// Loads the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors.
/// * [`load`]'s errors, as [`Error::Load`].
fn run(&self, job: Job) -> Result<(), Error> {
    load(&job)?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:8:1: DOC002 errors-doc: "[`load`]'s errors, as [`Error::Load`]" is another bullet for [`load`], which takes one bullet; remove it, and document its errors with "* [`load`]'s errors."
```

When the callee's one bullet doesn't fit, it is reported for its `as` clause instead, as [The `as`
clause](#the-as-clause) shows.

A bullet paired with an error or a call of the body still documents nothing when its `as` clause
fits none of the ways the body maps it, beside a bullet that does: a second `Returned directly`
bullet for an error, such as ``[`Error::A`], as [`Other`]`` beside ``[`Error::A`]`` for an
unconverted `Err(Error::A)`, and a bullet for a method call that another bullet with a different
qualifier also documents, as [Known limits](#known-limits-and-when-to-suppress) describes.

### Stale `Forwarded from calls` bullets

A bullet under `Forwarded from calls` is stale when the body never forwards the function it names. A
call whose result the body only inspects doesn't count:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`plan_events`]'s errors.
fn run(&self, job: Job) -> Result<(), Error> {
    if let Some(events) = self.plan_events(&job) {
        self.queue.push(events);
    }
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: "[`plan_events`]'s errors" names a function whose errors `run` never forwards
```

When the body forwards functions of the same name that no bullet documents, the finding suggests
how the file spells them, as [How calls and errors are matched to
bullets](#how-calls-and-errors-are-matched-to-bullets) resolves them: the calls whose errors leave
the fn first, in source order, then the nested ones. A method call on another receiver is suggested
as ``[`<type>::f`]``, with the method's type or trait in place of `<type>`:

```rust
use crate::storage::Storage;

/// Loads an entry.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors.
fn load_entry(id: u64) -> Result<Entry, Error> {
    Storage::load(id)
}
```

```console
$ yscope-linter example.rs
example.rs:9:1: DOC002 errors-doc: "[`load`]'s errors" names a function whose errors `load_entry` never forwards; if it documents a call that `load_entry` spells differently, write [`Storage::load`]
example.rs:11:14: DOC002 errors-doc: `load_entry` forwards errors from `Storage::load`, but `Forwarded from calls` has no bullet for it; add "* [`Storage::load`]'s errors."
```

A bullet is kept in these cases:

* The function is forwarded inside a closure or an `async` block that the fn doesn't run, such as
  the `upload` of a task spawned with `tokio::spawn(async move { upload().await?; Ok(()) });` and
  never awaited.
* It names, in a code span, a callable parameter of the fn that the body hands to a spawn fn by
  name, as in `let handle = tracker.spawn(body);`, whose task may run beyond the fn.
* It names the same-name fn that a trait impl method calls through `Self::`, its type or `self.`,
  and the file has no inherent fn of that name. See [Recursion](#recursion).

A function that the body only mentions is stale even beside an opaque site, and its errors go under
[`Forwarded from values`](#forwarded-from-values). This includes:

* A call that is the value of a closure or an async block, which the file declares to return
  something other than a `Result`, and the value call of a closure that declares a return type
  that isn't a `Result`, also in a closure that the fn doesn't run, as
  [Closure values](#closure-values) describes.

* A fn path or a callable parameter passed by name to a call, such as the `grpc_call` and `is_ok` of
  `retry(3, grpc_call, is_ok)`, as [Closures passed to a call](#closures-passed-to-a-call)
  describes, and a callable parameter that the body stores, as in `self.hooks.push(hook)`.

* A function whose task another fn spawns.
* A future of `select!` or `tokio::join!(..)`, whose result reaches the fn as a value.
* A call inside a macro whose arguments the rule can't parse, such as the `load` of
  `tracing::info!(id = ?id, "{}", load()?)`.

Beside an opaque site at the fn's own depth, the finding says so.

A bullet that names a type rather than a function gets a format finding instead.

### Wrong placement

An error documented in the wrong subsection is reported at its bullet, with the subsection it
belongs to, and documents what it names, so the body's error isn't reported as missing too:

* ``[`f`]'s errors`` under `Returned directly` documents a forwarded call.
* A head such as ``[`E::V`] if ..`` under `Forwarded from calls` documents an error.
* A head in either subsection that names what the body maps a call's error into, when the call has
  no bullet, such as ``[`Error::Sql`]`` for `.map_err(Error::Sql)`, documents the mapped call. The
  finding says which bullet replaces it, and a head for the errors of several calls gets one
  finding.
* A head in either subsection that names a function the body forwards, when the call has no
  bullet, such as ``[`load`] if loading fails``, documents the call. The finding says which bullet
  replaces it.
* Beside the call's bullet, such a head under `Forwarded from calls` is reported for removal, as
  under [`Returned directly`](#stale-returned-directly-bullets).
* A bullet with a [`returned from` clause](#builders-the-rule-cant-read) under `Forwarded from
  calls` documents the error that the callable builds.

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`load`]'s errors.
/// * [`Error::Sql`] if the query fails.
///
/// ## Forwarded from calls
///
/// * [`Error::Closed`] if the client is closed.
fn run(&self, job: Job) -> Result<(), Error> {
    if self.is_closed() {
        return Err(Error::Closed);
    }
    load(&job)?;
    self.query(&job).fetch_one().map_err(Error::Sql)?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: "[`load`]'s errors" documents a forwarded call; move it to `Forwarded from calls`
example.rs:8:1: DOC002 errors-doc: [`Error::Sql`] is what `run` maps `fetch_one`'s errors into; replace the bullet with "* [`<type>::fetch_one`]'s errors, as [`Error::Sql`]." under `Forwarded from calls`, with the method's type or trait in place of `<type>`
example.rs:12:1: DOC002 errors-doc: [`Error::Closed`] documents an error rather than a forwarded call; move it to `Returned directly`
```

## Diagnostics

Every diagnostic has the code `errors-doc`. Each one is reported once per error or callee, at its
first site, except an unfollowed binding, which is reported at each call:

* Missing errors point at the site: the `?`, the `Err`, the `ok_or` method, or the callee's name.
* Unfollowed bindings point at the binding's name in the call.
* Stale, wrong-placement, `as` and format findings point at the bullet.
* Section and subsection findings point at the header or the section's first line.

With `--diff` or `FILE:RANGES`, a diagnostic is kept when any line of its fn is selected, from its
first attribute or doc line to its closing brace. So deleting a bullet reports the call it
documented.

### Missing documentation

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` `f` returns [`E::V`] directly, but `Returned directly` has no bullet for it; add "* [`E::V`] if ..." `` | The body returns `E::V`, and no head names it. | Add the bullet. |
| `` `f` returns [`X::V`] directly, converted into [`E`], but `Returned directly` has no bullet for it; add "* [`X::V`], as [`E`], if ..." `` | The body converts `X::V` explicitly, such as with `.into()`. | Add the converted bullet. |
| `` `f` returns [`X`] directly, mapped into [`E::V`], but `Returned directly` has no bullet for it; add "* [`X`], as [`E::V`], if ..." `` | A traced task's join error, or an error that a closure passed to a call builds, is mapped explicitly, such as with `.map_err(E::V)`, or wrapped in an anyhow context outside an `anyhow` fn, as [`anyhow::Error`]. | Add the bullet with its `as` clause. |
| `` `f` returns [`X`] directly, mapped in more than one way (mapped into [`E::A`] and mapped another way), but `Returned directly` has no bullet for it; add "* [`X`] if ..." `` | The same, mapped by a mapping with more than one target, whose ways the parentheses list as for a call. | Add the bullet without `as`. |
| `` `f` forwards errors from `g`, but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors." `` | The body forwards `g`'s errors, and no bullet names `g` as [How calls and errors are matched to bullets](#how-calls-and-errors-are-matched-to-bullets) resolves it. `g` is `Self::h` for a call of the fn's own type through `self.`. In an [`anyhow` fn](#anyhow-fns), this includes `g` under `.context(..)` or `.with_context(..)`, also when `g` returns an `Option`, which an ``[`anyhow::Error`]`` head doesn't document. | Add the bullet, spelled as the file names `g` or with `g`'s full path. For an `Option`, the bullet stands for the `None` case. |
| `` `f` forwards errors from `g`, but `Forwarded from calls` has no bullet for it; add "* [`<type>::g`]'s errors.", with the method's type or trait in place of `<type>` `` | The same for a method call on a receiver other than `self`, whose type the rule can't name. Every finding that suggests a bullet for such a call says so, before the hint of an `[..]` placeholder. | Add the bullet, qualified by the method's type or trait. |
| `` `f` maps errors from `g` into [`E::V`], but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [`E::V`]." `` | The body maps `g`'s error into `E::V`, such as with `.map_err(..)`. In an [`anyhow` fn](#anyhow-fns), this finding and the others for a call suggest the bullet without `as`. | Add the bullet with its `as` clause. |
| `` `f` forwards errors from `g` in more than one way (unmapped and mapped into [`E::V`]), but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors." `` | The body forwards `g`'s errors in more than one way, such as unmapped and mapped, mapped into different errors, or by a mapping with more than one target, such as a closure that builds [`E::A`] or returns [`E::B`]. The parentheses list each way once, in body order: `unmapped`, ``mapped into [`E::A`]``, one for each target of a mapping with more than one, `mapped another way` for its targets that the rule can't name, ``converted into [`E`]``, ``converted into an error type that `errors-doc` can't name``, ``wrapped in an [`anyhow::Error`]`` and ``mapped with `m` ``. One finding is reported per callee, at its first site. | Add the bullet, without `as`. |
| `` `f` converts errors from `g` into [`E`], but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [`E`]." `` | The body converts `g`'s error explicitly. | Add the bullet with its `as` clause. |
| `` `f` wraps errors from `g` in an [`anyhow::Error`], but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [`anyhow::Error`]." `` | `.context(..)` on `g`'s error outside an `anyhow` fn. | Add the bullet with its `as` clause. |
| `` `f` maps errors from `g` with `m`, which `errors-doc` can't resolve, but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [..].", naming what the errors become in place of `[..]` `` | The mapper `m` can't be resolved. | Add the bullet, with an `as` clause that links what `m` builds. |
| `` can't tell whether `g` can fail: add "* [`g`]'s errors." if it can, or declare the closure's return type, as in `\|..\| -> T { .. }`, if it can't `` | The value of a closure passed to a call whose error leaves the fn is a call of `g`, whose return type the rule can't read, as [Closure values](#closure-values) describes. The bullet takes the `as` clause of the outer call's adaptor. | Add the bullet if `g` can fail, or declare the closure's return type, such as `\|\| -> T { g(..) }`, or pass `g`'s path in place of the closure. |
| `` `f` returns the [`E`] that `h` builds, but `Returned directly` has no bullet for it; add a bullet for the variant `h` builds, or "* [`E`] if ..." `` | `Err(h(..))` returns an error that the [helper](#helpers) `h` of the file builds, and the scan can't resolve which. `E` is `h`'s return type. | Add a bullet for the error `h` builds. |
| `` `f` returns an error that `h` builds, but `Returned directly` has no bullet for it; add a bullet for the variant `h` builds `` | The same, when `h`'s return type isn't known, such as for a method `reader.corrupt(..)`. | Add a bullet for the error `h` builds. |
| `` `f` returns the error that `b` builds, but `Returned directly` has no bullet for it; add "* [`E`] returned from `b` if ..." `` | The body returns an error that `b`, a [builder the rule can't read](#builders-the-rule-cant-read), builds, and no bullet names `b`. `E` is the error's type, or the `Type` of a constructor fn `Type::ctor`. A callable parameter is a code span, and a fn is a link, such as ``[`errors::not_found`]``. A conversion adds its `as` clause, after ", converted into [`E`]" in the description. | Add the bullet. |
| `` `f` returns the error that `b` builds, but `Returned directly` has no bullet for it; add "* [`<type>`] returned from [`b`] if ...", with the type that `b` returns in place of `<type>` `` | The same, when the error's type isn't known. | Add the bullet, with the type that `b` returns as the head. |
| `` `f` can fail, but its `# Errors` section has no subsection; document its errors under `## Returned directly` and `## Forwarded from calls` `` | A section without subsections, in a fn whose body has an error source. | Add the subsections. |
| `` `f` can fail, but its `# Errors` section has no subsection; document the errors of the values it forwards under `## Forwarded from values` `` | The same, in a fn whose only error sources are [opaque sites](#opaque-sites) at its own depth. A fn whose only opaque sites are in nested scopes, such as closures, gets no finding. | Add the subsection. |

### `as` clauses

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` `f` maps errors from `g` into [`E::V`], but its bullet has no `as` clause; write "* [`g`]'s errors, as [`E::V`]." `` | The call's errors are mapped explicitly, and its bullet has no `as`. | Add the `as` clause. |
| `` `f` maps errors from `g` into [`E::V`], but its bullet says ", as [`E::W`]"; write "* [`g`]'s errors, as [`E::V`]." `` | The `as` target doesn't match what the mapping builds. | Name the mapping's target. |
| `` `f` forwards errors from `g` without mapping them explicitly, but its bullet says ", as [`E`]"; write "* [`g`]'s errors." `` | The call's error leaves through `?` or unchanged, which takes no `as`. | Remove the `as` clause. |
| `` `f` forwards errors from `g` in more than one way (mapped into [`E::A`] and mapped into [`E::B`]), which takes no `as` clause, but its bullet says ", as [`E::A`]"; write "* [`g`]'s errors." `` | `g`'s errors leave the fn in more than one way, listed as in the missing finding, also by one mapping with more than one target, and its bullet has an `as` clause. | Remove the `as` clause, and describe the mappings in the free text if it helps. |
| `` `f` returns [`X`] directly, mapped in more than one way (mapped into [`E::A`] and mapped into [`E::B`]), which takes no `as` clause, but its bullet says ", as [`E::A`] or [`E::B`]"; write "* [`X`] if ..." `` | The same for a `Returned directly` bullet of an error mapped with more than one target, such as a join error. | Remove the `as` clause. |
| `` `f` converts errors from `g` into [`E`], but its bullet says ", as [`E::A`] or [`E::B`]", which names more than one target; write "* [`g`]'s errors, as [`E`]." `` | An `as` clause that lists more than one link, where the mapping needs one: a conversion, a mapping into one error, an unresolved mapper or a converted `Returned directly` error. | Name the one target. |
| `` `f` is an `anyhow` fn, whose bullets take no `as` clause, but "[`g`]'s errors, as [`anyhow::Error`]" has one; write "* [`g`]'s errors." `` | A `Forwarded from calls` bullet with an `as` clause in an [`anyhow` fn](#anyhow-fns), whatever the mapping, when the bullet has no other finding. | Remove the `as` clause. |
| `` `f` is an `anyhow` fn, whose bullets take no `as` clause, but "[`E::A`], as [`anyhow::Error`]" has one; write "* [`E::A`] if ..." `` | The same for a `Returned directly` bullet, also in a trait method declaration's contract. | Remove the `as` clause. |
| `` `f` returns [`X::V`] directly, converted into [`E`], but its bullet has no `as` clause; write "* [`X::V`], as [`E`], if ..." `` | An explicitly converted error without `as`. | Add the `as` clause. |
| `` `f` returns [`X`] directly, mapped into [`E::V`], but its bullet has no `as` clause; write "* [`X`], as [`E::V`], if ..." `` | An explicitly mapped join error or closure error without `as`. | Add the `as` clause. |
| `` `f` returns [`E::A`] directly without converting it, but its bullet says ", as [`E`]"; write "* [`E::A`] if ..." `` | An `as` clause on an error that isn't converted. | Remove the `as` clause. |
| `` `f` returns [`E::A`] directly, converted from [`X::V`] by a `From` conversion of this file, which needs no `as`, but its bullet says ", as [`E::A`]"; write "* [`E::A`] if ..." `` | An `as` clause on an error that a same-file `From` respells. | Name the converted variant without `as`. |
| `` `f` returns [`E::V`] directly without converting it, but its bullet names [`X`] and says ", as [`E::V`]"; name the error by its outermost constructor, as "* [`E::V`] if ..." `` | A bullet whose head pairs with no error names an error the fn builds only in its `as` clause, such as ``[`Inner::X`], as [`E::V`]`` for `Err(E::V(Inner::X))`. The error is named by its [outermost constructor](#what-builds-an-error), and the message describes its conversion as the other `as` findings do. One finding is reported per error the `as` clause names. | Name the error by its outermost constructor, with the `as` clause of its conversion, if any. Name the inner value in the free text if it helps. |

A mapper that may build more than one error takes no `as` clause:

```rust
fn classify(error: DbError) -> Error {
    if error.is_too_large() {
        return Error::PayloadRejected;
    }
    Error::Timeout
}

/// Inserts a row.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`insert`]'s errors, as [`Error::PayloadRejected`].
fn insert_row(row: Row) -> Result<(), Error> {
    insert(row).map_err(classify)
}
```

```console
$ yscope-linter example.rs
example.rs:14:1: DOC002 errors-doc: `insert_row` forwards errors from `insert` in more than one way (mapped into [`Error::Timeout`] and mapped into [`Error::PayloadRejected`]), which takes no `as` clause, but its bullet says ", as [`Error::PayloadRejected`]"; write "* [`insert`]'s errors."
```

### Stale documentation and wrong placement

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` `f` returns nothing, so it can't fail; remove its `# Errors` section `` | An `# Errors` section on a fn that returns nothing: no return type, `()`, or an `impl Future` of `()`, such as an `async fn` without a return type. See [Which fns are checked](#which-fns-are-checked). The `#`s are the header's level. | Remove the section, and describe in prose what the fn does with the errors it handles. |
| `` `f` never returns, so it can't fail; remove its `# Errors` section `` | The same, for a fn that returns `!` or an `impl Future` of `!`. | The same. |
| `` [`E::V`] is documented under `Returned directly`, but `f` never returns it directly; remove the bullet, or document the call that returns it under `Forwarded from calls` `` | See [Stale `Returned directly` bullets](#stale-returned-directly-bullets). | Document the call that returns it, or remove the bullet. |
| `` [`E::V`] is documented under `Returned directly`, but `f` never returns it directly; remove the bullet, document the call that returns it under `Forwarded from calls`, or, if a value that `f` forwards carries it, move the bullet under `Forwarded from values` `` | The same, in a fn with an opaque site at its own depth. | The same, or move the bullet under `Forwarded from values` if the error leaves the fn through the site. |
| `` [`I::X`] names data of [`E::V`], which is the head of the error that `f` builds; remove the bullet `` | A head that names only values inside an error that the fn builds, such as ``[`Inner::X`]`` for `Err(Outer::V(Inner::X))`. See [Stale `Returned directly` bullets](#stale-returned-directly-bullets). | Remove the bullet, and name the value in the free text of the error's bullet if it helps. |
| `` "[`g`]'s errors" names a function whose errors `f` never forwards `` | See [Stale `Forwarded from calls` bullets](#stale-forwarded-from-calls-bullets). The body never calls `g`, or calls it without forwarding its error. | Name the function that is forwarded, or remove the bullet. |
| `` "[`g`]'s errors" names a function whose errors `f` never forwards; if it documents a call that `f` spells differently, write [`h`] `` | The same, and the body forwards `h`, of the same last segment, which no bullet documents, such as `Storage::load` for ``[`load`]``. Several spellings are joined with `or`, and a method call on another receiver is ``[`<type>::h`]``. The hint also follows the advice beside an opaque site. | Write the bullet as the file spells the call, or remove it. |
| `` "[`g`]'s errors" names a function whose errors `f` never forwards from a call; remove the bullet, or, if a value that `f` forwards carries them, move the bullet under `Forwarded from values` `` | The same, in a fn with an opaque site at its own depth. | The same, or move the bullet under `Forwarded from values` if `g`'s errors reach the fn in a value, such as a task handle or a `select!` arm's binding. |
| `` "[`g`]'s errors, as [`E::V`]" is another bullet for [`g`], which takes one bullet; remove it, and document its errors with "* [`g`]'s errors." `` | A second bullet for a callee, whatever its `as` clause, spelled as the first or another way that the file resolves to the same path. See [Bullets that document nothing](#bullets-that-document-nothing). The suggestion is the bullet that the callee's forwards need. | Remove the bullet, and fix the first one as suggested. |
| `` "[`g`]'s errors, as [`E::V`]" is another bullet for [`g`], which takes one bullet; remove it `` | The same, when the first bullet is stale. | Remove the bullet. |
| `` "[`g`]'s errors" documents a forwarded call; move it to `Forwarded from calls` `` | See [Wrong placement](#wrong-placement). | Move the bullet. |
| `` [`E::V`] documents an error rather than a forwarded call; move it to `Returned directly` `` | See [Wrong placement](#wrong-placement). | Move the bullet. |
| `` [`E::V`] is what `f` maps `g`'s errors into; replace the bullet with "* [`g`]'s errors, as [`E::V`]." under `Forwarded from calls` `` | See [Wrong placement](#wrong-placement). | Replace the bullet. |
| `` [`E::V`] is what `f` maps [`X`] into; replace the bullet with "* [`X`], as [`E::V`], if ..." `` | A head that names the target of a mapped join error or closure error, such as ``[`Error::TaskJoin`]`` for `handle.await.map_err(Error::TaskJoin)`. | Replace the bullet. |
| `` [`g`] names a function whose errors `f` forwards rather than an error; replace the bullet with "* [`g`]'s errors." under `Forwarded from calls` `` | See [Wrong placement](#wrong-placement). | Replace the bullet. |
| `` [`E::V`] is what `f` maps `g`'s errors into, which "* [`g`]'s errors, as [`E::V`]." documents under `Forwarded from calls`; remove the bullet `` | A head for a mapped error beside the call's bullet. See [Stale `Returned directly` bullets](#stale-returned-directly-bullets). | Remove the bullet. |
| `` [`g`] names a function rather than an error, and `Forwarded from calls` documents the errors that `f` forwards from it; remove the bullet `` | A head that names a forwarded function beside the call's bullet. | Remove the bullet. |
| `` "[`S::g`]'s errors, as [`E::V`]" documents nothing: `f` forwards errors from `S::g` without mapping them explicitly; remove the bullet `` | A bullet for a method call that another bullet with a different qualifier also documents, whose `as` clause fits none of the calls. See [Bullets that document nothing](#bullets-that-document-nothing). The message describes each way the body maps the calls' errors. | Remove the bullet. |
| `` "[`E::A`], as [`X`]" documents nothing: `f` returns [`E::A`] directly without converting it; remove the bullet `` | The same for a direct bullet. | Remove the bullet. |
| `` "`attempt`'s errors" names a closure, which is never a callee; document the calls whose errors `attempt` returns, which `f` forwards `` | A call bullet that names a closure the body binds with `let`, linked or in a code span. | Document the closure's calls. |
| `` "[`E`] returned from `b`" names `b` as the builder of an error, but `f` returns no error that `b` builds; remove the bullet, or, for a fn of this file or a `let` closure, name the variant it builds `` | A [`returned from` clause](#builders-the-rule-cant-read) that names no builder of an error the fn returns, such as a parameter that the fn only passes on, a same-file fn or a `let` closure. | Remove the bullet, or name the variant that the fn or closure builds. |
| `` [`E`] returned from `b` documents an error rather than a forwarded call; move it to `Returned directly` `` | A bullet with a `returned from` clause under `Forwarded from calls`. | Move the bullet. |

### `returned from` clauses

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` `f` returns the error that `b` builds, but its bullet has no `returned from` clause; write "* [`E`] returned from `b` if ..." `` | A bullet in the old form without the clause, for an error that a [builder the rule can't read](#builders-the-rule-cant-read) builds: the first bullet, in bullet order, that documents nothing else and whose head names the error's type, the fn's error type or a variant of either, or any head when the error's type is unknown. The suggestion and its hints are those of the missing finding. A bullet with a format finding documents the error silently. | Write the suggested bullet. |
| `` `f` returns the error that `b` builds, but its bullet says "returned from `c`"; write "* [`E`] returned from `b` if ..." `` | The first bullet whose clause names a callable that builds no error the fn returns, with a head that fits, while no bullet names `b`. | Name the builder. |
| `` `f` returns the error that `b` builds, of type [`E`], but its bullet names [`H`]; write "* [`E`] returned from `b` if ..." `` | A bullet that names `b` with a head that names neither `E` nor a variant of it. | Fix the head. |
| `` `f` returns the error that `b` builds, converted into [`E`], but its bullet has no `as` clause; write "* [`T`] returned from `b`, as [`E`], if ..." `` | A bullet that names `b` without the `as` clause of an explicit conversion, or with one that doesn't fit, as for a head. | Fix the `as` clause. |
| `` a code span names a parameter, but `f` has no parameter `b`; link the function, as "* [`E`] returned from [`b`] if ..." `` | A clause that names a fn in a code span. | Link the function. |

### Format findings

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` this bullet is outside the subsections and documents nothing; move it to `## Returned directly` or `## Forwarded from calls` `` | A bullet before the first subsection, or in a section without subsections. | Move it. |
| `` `Returned Directly:` isn't an `# Errors` subsection; write the heading as `## Returned directly` `` | A title that differs from a known one in case or by a trailing `:`. | Fix the heading. |
| `` `Notes` isn't an `# Errors` subsection, and its content documents nothing; use `## Returned directly`, `## Forwarded from calls` or `## Forwarded from values` `` | Another subsection title. | Use a known subsection. |
| `` write `### Returned directly` one level below the `Errors` header, as `## Returned directly` `` | A subsection header at another level. | Fix the level. |
| `` the subsections go in the order `## Returned directly`, `## Forwarded from calls`, `## Forwarded from values`; move `## Returned directly` up `` | Subsections out of order. | Reorder them. |
| `` the section has a second `## Forwarded from calls` subsection; merge them `` | Two subsections of a kind. | Merge them. |
| `` `## Returned directly` documents nothing; add its bullets or remove the subsection `` | An empty subsection. | Remove it. |
| `` `## Forwarded from values` documents nothing; describe the errors of the values that `f` forwards `` | An empty `Forwarded from values` subsection in a fn with an [opaque site](#spawned-tasks-and-other-opaque-sites) at its own depth, which [`errors-doc-opaque`](errors-doc-opaque.md) requires the subsection for once the site is confirmed. | Describe the values' errors in it. |
| `` start the bullet with a link to the error it documents, such as "* [`Error::NotFound`] if ..." `` | A `Returned directly` bullet without a linked head. | Link the error. |
| `` a bullet documents one error; write a bullet for each of [`E::A`] and [`E::B`] `` | Several heads in one bullet. | Split the bullet. |
| `` `returned from` names the callable that builds the error; follow it with a parameter in a code span or a link to a function, such as "* [`Error`] returned from `not_found` if ..." `` | `returned from` after a head, followed by neither a link nor a one-segment code span. The head documents what it names. | Name the callable, or reword free text that starts with `returned from`. |
| `` this bullet names no function; write "* [`path::to::func`]'s errors." `` | A `Forwarded from calls` bullet that doesn't start with a link or a code span. | Name the function. |
| `` this bullet names no function; write "* `decode`'s errors." `` | The same, when a code span in the bullet names a parameter of the fn. | Forward the parameter with a code span. |
| `` a code span names a parameter, but `f` has no parameter `load`; link the function, as "* [`load`]'s errors." `` | A `Forwarded from calls` bullet that starts with a code span naming no parameter of the fn. | Link the function. |
| `` a bullet documents one call; write a bullet for each of [`a`] and [`b`] `` | Several functions in one bullet. | Split the bullet. |
| `` write "* [`g`]'s errors.", followed by ", as [`E::V`]" if the errors are mapped explicitly `` | A link, or a code span naming a parameter, followed by other wording than `'s errors`. The suggestion keeps the code span. | Use the wording. |
| `` "[`tokio::task::JoinHandle`]'s errors" names a type, not a function; name the function whose errors are forwarded, or write "* [`tokio::task::JoinHandle`] if ..." under `## Returned directly` for an error the fn returns `` | The named path's last segment is UpperCamelCase. | Name the function, or move it to `Returned directly`. |
| `` name each `as` target with an intra-doc link, such as ", as [`Error::Sql`]" `` | An `as` target that isn't a link, such as `[..]`. | Link the target. |
| `` list the bullets without `as` before the bullets with `as`; move this bullet up `` | A bullet without `as` after one with `as`. | Reorder the bullets. |
| `` the docstring has a second `# Errors` section at the same level; merge them `` | Two `Errors` headers of the same level. | Merge the sections. |
| `` write the header as `# Errors`, without the colon `` | An `# Errors:` or `# Errors :` header in a docstring without an `# Errors` section. The message keeps the header's level, such as `## Errors`. | Remove the colon. |

The subsection headings in the messages use the section's level, such as `###` under `## Errors`.

```rust
/// Submits a job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * Forward [`validate`]'s return values on failure.
/// * [`normalize`]' errors.
/// * [`insert`]'s errors, as [..].
/// * [`sqlx::Error`] if the DB fails.
/// * [`tokio::task::JoinHandle`]'s errors.
///
/// ### Returned directly
///
/// * [`Error::Empty`] or [`Error::Invalid`] if the request is malformed.
fn submit(request: Request) -> Result<(), Error> {
    if request.is_empty() {
        return Err(Error::Empty);
    }
    validate(&request)?;
    normalize(&request)?;
    insert(&request).map_err(to_status)?;
    Ok(())
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: this bullet names no function; write "* [`path::to::func`]'s errors."
example.rs:8:1: DOC002 errors-doc: write "* [`normalize`]'s errors.", followed by ", as [`E::V`]" if the errors are mapped explicitly
example.rs:9:1: DOC002 errors-doc: name each `as` target with an intra-doc link, such as ", as [`Error::Sql`]"
example.rs:10:1: DOC002 errors-doc: [`sqlx::Error`] documents an error rather than a forwarded call; move it to `Returned directly`
example.rs:11:1: DOC002 errors-doc: "[`tokio::task::JoinHandle`]'s errors" names a type, not a function; name the function whose errors are forwarded, or write "* [`tokio::task::JoinHandle`] if ..." under `## Returned directly` for an error the fn returns
example.rs:13:1: DOC002 errors-doc: the subsections go in the order `## Returned directly`, `## Forwarded from calls`, `## Forwarded from values`; move `## Returned directly` up
example.rs:13:1: DOC002 errors-doc: write `### Returned directly` one level below the `Errors` header, as `## Returned directly`
example.rs:15:1: DOC002 errors-doc: a bullet documents one error; write a bullet for each of [`Error::Empty`] and [`Error::Invalid`]
example.rs:20:23: DOC002 errors-doc: `submit` forwards errors from `validate`, but `Forwarded from calls` has no bullet for it; add "* [`validate`]'s errors."
```

A bullet that names no function documents nothing, so its call is reported as missing too:

```rust
/// Decodes a frame.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * The error from `decode`.
fn decode_frame(decode: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {
    decode()
}
```

```console
$ yscope-linter example.rs
example.rs:7:1: DOC002 errors-doc: this bullet names no function; write "* `decode`'s errors."
example.rs:9:5: DOC002 errors-doc: `decode_frame` forwards errors from `decode`, but `Forwarded from calls` has no bullet for it; add "* `decode`'s errors."
```

### Unfollowed bindings

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` `f` calls `p` through `b`, a `let` binding that `errors-doc` doesn't follow; call `p` directly `` | The body calls `b`, a `let` binding of the fn path `p`, such as `fetch(self, a)` after `let fetch = Self::load;`. The call forwards nothing. A type's constructor fn, such as `DecodeError::new`, is followed instead. See [Closures called by name](#closures-called-by-name). | Call `p` directly, as in `Self::load(self, a)`, and document its errors. |

### Contract findings

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` a trait method declaration's `# Errors` section is either only a `## Returned directly` subsection or exactly "Implementations document their errors." `` | A declaration's section without subsections and with other content, or empty. | Use one of the two forms. |
| `` ... is either only a `## Returned directly` subsection or exactly "Implementations document their errors.", not both; remove one `` | The sentence and a subsection. | Keep one. |
| `` ... is either only a `## Returned directly` subsection or exactly "Implementations document their errors."; remove the prose before the subsections `` | Other prose before a declaration's subsections. | Remove the prose. |
| `` a trait method declaration's contract has only a `## Returned directly` subsection; remove `## Forwarded from calls` `` | Another subsection in a declaration. | Remove it. |
| `` a trait method declaration's contract lists errors, not forwarded calls; replace "[`g`]'s errors" with the errors it returns `` | A forwarded call under a declaration's `Returned directly`. | List the errors. |
| `` an `as` clause names one target, but "[`X`], as [`E::A`] or [`E::B`]" names more than one; write "* [`X`] if ..." and name the targets in the free text `` | A declaration's bullet whose `as` clause lists more than one link, outside an `anyhow` fn. | Remove the `as` clause, and name the targets in the free text. |

### Other diagnostics

* `parse-error: syn failed to parse the file (...); errors-doc is skipped`: the rule can't check a
  file that `syn` can't parse. `comment-greedy-wrap` still checks it. When other rules that need
  the syntax tree are enabled too, the one diagnostic names them all, such as `errors-doc,
  symbol-order are skipped`.
* `` parse-error: can't tell whether this file is a `#[cfg(test)]` module: ... ``: the rule skips
  test code, and the parent file can't be read or parsed. See [Which fns are
  checked](#which-fns-are-checked).

## Migrating

A section may get new findings from the rules for closures passed to calls, `let` closures called by
name, spawned tasks, future wrappers, pass-through helpers and error factories:

* For a closure or an async block passed to a call in a return position, add a bullet for each call
  and error that leaves the closure, beside the call's bullet, with the call's `as` clause. Where
  the [assumption](#closures-passed-to-a-call) doesn't hold, suppress the call's findings with a
  statement-level `allow(errors-doc)` instead. A confirmed opaque site in such a closure now needs
  `## Forwarded from values`.
* For a `let` closure called by name in a return position, or whose error a `match` or an `if let`
  on the call passes on, add a bullet for each call and error that leaves the closure, as for a
  closure that runs in place, with the `as` clause of the closure's own adaptor, such as
  ``[`create_dir_all`]'s errors, as [`anyhow::Error`].`` for `|d| create_dir_all(d).context("..")`
  outside an `anyhow` fn. Move an `allow(errors-doc)` from the closure's `let` to the call's
  statement. A confirmed opaque site in such a closure now needs `## Forwarded from values`.
* For a call of a `let` binding of a fn path, such as `fetch(self, a)` after
  `let fetch = Self::load;`, call the fn path directly and document its errors.
* For a traced task, add the join error's head under `Returned directly`, such as
  ``[`tokio::task::JoinError`], as [`Error::TaskJoin`], if ..``, in place of a head that names the
  mapping's target, such as ``[`Error::TaskJoin`] if ..``. Move the bullets of the task's calls from
  `## Forwarded from values` back under `## Forwarded from calls`, and remove a bullet for the spawn
  fn. Remove the `allow(errors-doc-opaque)` on the `.await` or `.join()` statement, which is now
  reported as unused, and `## Forwarded from values` if nothing else needs it.
* For a [future wrapper](#future-wrappers) around an awaited, bound or matched call, replace the
  wrapper's bullet, such as ``[`Box::pin`]'s errors.``, with a bullet for the wrapped call, with the
  `as` clause of its adaptor. For an async block that the fn awaits behind a wrapper, or passes to a
  call behind `Box::new(..)` or a tracing wrapper such as `.instrument(..)`, and for a closure
  passed to a call, run by a task or bound with `let` and called or passed by name behind
  `Box::new(..)`, add a bullet for each call and error that leaves the block or the closure, and
  remove a bullet for `Box::new` or for the closure's name. For a wrapper around a value that isn't
  a call, a binding of one or a callable parameter, such as `Box::pin(self.fut).await?` or
  `let f = Box::pin(async { .. }); f.await?`, for the bound awaited value of a wrapped binding, as
  in `let r = Box::pin(f).await; r?`, and for a closure called in place whose value is a wrapped
  async block, as in `(|| Box::pin(async { .. }))().await?`, confirm the new opaque site, or await
  the async block in place. For a task handle awaited behind a wrapper, as in
  `Box::pin(tokio::spawn(run())).await??`, document the task as a traced one, as above.
* For a `match` or an `if let` on a binding of a call under an error adaptor, such as
  `match r.map_err(Error::Io) { .. }`, add a bullet for the call with the adaptor's `as` clause, and
  remove the `allow(errors-doc-opaque)` on the statement, which is now reported as unused.
* For a helper that isn't a pass-through helper any more, such as an `async` one or a `self.`
  method, replace the call's plain bullet and the heads of the helper's errors with one bullet for
  the call, with the `as` clause that [The `as` clause](#the-as-clause) gives its targets. For an
  error-building helper that doesn't qualify, keep or add a head that names its return type or a
  variant of it.
* For an [error factory](#what-builds-an-error), add a head under `Returned directly` for each error
  it builds in `Err(..)`, `.ok_or(..)` or `.ok_or_else(..)`, or in a call bound with `let` and
  returned, and remove the heads now reported as stale. For a factory whose value is a conversion,
  give the head the `as` clause the finding names, such as ``[`Error::TooLarge`], as [`Outer`]``.
  For a factory named in `.ok_or_else(..)`, remove the `allow(errors-doc-opaque)` now reported as
  unused (`LNT003`), and `## Forwarded from values` if nothing else needs it. For a call mapped by
  a `let` closure whose parameter shares a name with an earlier binding, as in
  `load().map_err(wrap)?` with `let wrap = |e| Error::Wrap(e);` after `let e = Error::A;`, rewrite
  its `as` clause to the target the finding names.

A section may also get new findings from the attribution of calls to their callees, from the scope
of unqualified names and from the `as` targets of variant mappers:

* For a fn path or a callable parameter passed by name to a call, as in `helper(a, b).await?`,
  `retry(3, grpc_call, is_ok)` or `cell.get_or_try_init(Self::init).await?`, replace the
  argument's bullet, now reported as stale, with a bullet for the callee, such as
  ``[`OnceCell::get_or_try_init`]'s errors.``. To keep documenting the argument's errors, pass a
  closure that calls it, as [Closures passed to a call](#closures-passed-to-a-call) describes.
* Remove a bullet for a callable parameter that the body only mentions, such as one it stores or
  passes to a call, unless the fn hands it to a spawn fn by name.
* For a name that a local binding shadows, or a fn of a nested module, such as the `wrap` of
  `for wrap in mappers { load().map_err(wrap)?; }` or a helper in `#[cfg(test)] mod tests`, write
  the callee and `as` clause the findings name: a bullet for the binding's name or the nested fn is
  stale, and a mapper that the rule now can't resolve needs an `as` clause with any target.
* For a mapper that builds a tuple variant, such as
  `.map_err(|e| WireError::Overflow(Detail::new(e)))`, replace an `as` target that names something
  in the variant's arguments, such as ``[`Detail`]``, ``[`String`]`` or an inner variant, with the
  variant, ``[`WireError::Overflow`]``, as the finding suggests.

A section may also get new findings from the reading of [closure values](#closure-values):

* Remove the bullets now reported as stale: one for a call that is a closure's value and that the
  file declares to return something other than a `Result`, such as ``[`hook_context`]'s errors.``
  for `|| self.hook_context(id)`, also in a closure that the fn doesn't run, such as
  `.map(|id| make_context(*id))`, and one for the value call of a closure that declares a return
  type that isn't a `Result`.
* Remove a statement-level `allow(errors-doc)` written only because a closure's value can't fail,
  such as the one on `retry_with_backoff(|| self.hook_context(id))`, which is now reported as unused
  (`LNT003`). The findings of the outer call that it hid are then reported.
* For a closure whose value calls a fn of another file that can't fail, such as
  `|| HookContext::job(job_id)` or `|channel| { XClient::new(channel) }`, declare the closure's
  return type, as in `|| -> HookContext { HookContext::job(job_id) }`, or pass the fn path, as in
  `ConnectionPool::connect(endpoint, XClient::new)`, in place of an `allow(errors-doc)`. Keep the
  call's bullet if it can fail.

A section may also get new findings from the matching of call bullets by the full paths that the
file's `use` items and declared items resolve, as [How calls and errors are matched to
bullets](#how-calls-and-errors-are-matched-to-bullets) describes:

* Qualify the bullet of a method call on a receiver other than `self`, such as
  ``[`Store::load`]'s errors.`` for `self.store.load(id)`, and of the last method of a chain.
* Write ``[`Self::f`]``, or the path of the type or the implemented trait, for `Self::f(..)`, for a
  path through the type or the trait, and for `self.f()` of a method that the file defines for the
  fn's own type. Any qualified bullet documents `self.f()` of a method that the file doesn't define.
* Spell the bullet of a path call as the file names the call, or with the full path that its
  imports resolve to: ``[`JobState::try_from`]`` or ``[`spider_core::JobState::try_from`]`` under
  `use spider_core::JobState;`, and ``[`Storage::load`]`` or ``[`crate::storage::Storage::load`]``
  under `use crate::storage::Storage;`. A bullet that spells another path to a re-exported item is
  stale, and the finding suggests the file's spelling.
* Keep a one-segment bullet only for a free fn of the module or one that a `use` item imports, a
  callable parameter or a local binding, and an unresolved one-segment call. A qualified call needs
  a qualified bullet even when nothing resolves it, such as ``[`String::from_utf8`]`` or
  ``[`fs::read`]``.
* Replace a qualified bullet for a same-file free fn, such as ``[`Cache::load`]`` for `load(id)`,
  with ``[`load`]`` or a rooted path such as ``[`crate::cache::load`]``.

A section may also get new findings from the error sources that the rule now traces:

* For a traced task handle run by a timeout, as in `timeout(d, handle).await???`, add the join
  error's head under `Returned directly` and the bullets of what the task runs, remove a bullet for
  the spawn fn, and remove the `allow(errors-doc-opaque)` now reported as unused (`LNT003`).
* For `.context()` or `.with_context()` called with no argument or several, such as a same-file
  `self.context()?`, add a bullet for the method, and remove the ``, as [`anyhow::Error`]`` bullet
  or the confirmations that it needed.
* For a plain block bound with `let` and returned later, as in `let r = { .. load(key) }; r?`, add a
  bullet for its tail call, or a head for its tail `Err(..)`, and remove the confirmation of `r?`.
* For a binding of a value that is always `Ok(..)`, remove its `allow(errors-doc-opaque)`, now
  reported as unused, and a `## Forwarded from values` subsection that only said there are none, now
  reported as unneeded. A fn left with no error source may have its `# Errors` section reported too.
* For `let f = Type::ctor;`, add the `Type` head for `Err(f(x))`, fix the `as` clause of
  `.map_err(f)` as the finding names it, add ``[`Type::ctor`]'s errors.`` for `f(x)?`, and remove
  the workaround that called the constructor in a closure.
* For an operator expression that `Err(..)` returns, as in
  `let total = reserved + usage; return Err(total);`, add a head that names the fn's error type,
  such as ``[`Usage`]``, and remove the confirmation of the site.
* For the `Ok(r)` of a `match` or an `if let` on a timeout, and for a `let` of a traced task's
  result, as in `let r = handle.await.expect(..); r`, also under `?`, add the bullets of what the
  future or the task runs, and remove the confirmation of the site.

A section may also get new findings from naming an error the fn builds by its [outermost
constructor](#what-builds-an-error):

* Re-spell a bullet that names an inner value with the wrapping variant as its `as` target, now
  reported at the bullet, by the variant: ``[`Inner::X`], as [`Outer::V`]`` becomes
  ``[`Outer::V`]``, and ``[`String`], as [`WireError::Overflow`]`` becomes
  ``[`WireError::Overflow`]``. Under a trailing conversion, ``[`Inner::X`], as [`Mid::W`]`` for
  `Err(Mid::W(Inner::X).into())` becomes ``[`Mid::W`], as [`E`]``, with the fn's error type or a
  variant of it as the target, or the converted variant without `as` when the same file declares
  the `From` conversion, as the finding names it.
* For a bare inner head without an `as` clause, such as ``[`Inner::X`]`` for
  `Err(Outer::V(Inner::X))`, add the bullet for the outer variant that the "no bullet" finding at
  the site names, and remove the old bullet, which is reported as data of the variant.
* Sites that differ only in their inner values are now one error, reported once. Bullets that now
  share a head may stay, one per condition, or merge into one bullet with condition sub-bullets.
  Name the inner value in the free text if it helps, as in
  ``* [`Outer::V`] if the state is missing, with [`Inner::X`] as its cause.``
* For an error that a closure passed to a call builds and the call's adaptor maps, add the bullet
  that the "no bullet" finding at the closure's `Err` names, such as
  ``[`Outer::V`], as [`Error::A`]``, and remove the old inner-first bullet, which is reported as
  data of the error, as [Known limits](#known-limits-and-when-to-suppress) describes.
* Remove a bare `Returned directly` head that names a value inside a mapper's target, such as
  ``[`Inner::A`]`` beside `load(n).map_err(|_| Outer::V(Inner::A))`, now reported as data of the
  target, ``[`Outer::V`]``, in place of the finding that named the call's bullet.

A section may also get new findings from documenting each callee with [one
bullet](#the-as-clause), and from taking no `as` clause in [`anyhow` fns](#anyhow-fns):

* Merge the bullets of a callee into one: the second and later ones are reported for removal,
  whatever their `as` clauses, such as ``[`load`]'s errors, as [`Error::Db`].`` beside
  ``[`load`]'s errors.``, or ``[`store::load`]'s errors.`` beside ``[`load`]'s errors.`` under
  `use store::load;`. When the callee's errors leave the fn in more than one way, unmapped and
  mapped, or mapped into different errors, its bullet takes no `as` clause, and free text after it
  may describe the mappings, as in ``* [`load`]'s errors, mapped into [`Error::Db`] when ..``. A
  callee mapped one way into one target keeps its `as` clause.
* In an `anyhow` fn, drop every `as` clause, under `Returned directly` and `Forwarded from calls`:
  ``[`encode`]'s errors, as [`anyhow::Error`].`` becomes ``[`encode`]'s errors.``, merged with the
  callee's plain bullet if it has one, and ``[`tokio::task::JoinError`], as [`Error::Join`], if ..``
  becomes ``[`tokio::task::JoinError`] if ..``. A trait method declaration that returns an
  `anyhow::Result` drops them from its contract too.

A section may also get new findings from reading [constructor closure values](#closure-values) as
values, from binding the names of `match` arms to the matched call, as [What
forwards](#what-forwards) describes, and from checking [fns that can't
fail](#which-fns-are-checked):

* Remove an `allow(errors-doc)` on a closure whose value is a constructor, such as
  `|| ClientError::QueryJobNotFound(id)`, which is now reported as unused.
* For an arm whose name binds the matched call and is used under an adaptor, such as
  `result => result.map_err(Failure::Local)?`, replace the `Returned directly` head for the
  adaptor's target, such as ``[`Failure::Local`] if ..``, with the call's bullet and its `as`
  clause, ``[`write`]'s errors, as [`Failure::Local`].``, beside the call's other ways if it has
  any. Remove an `allow(errors-doc-opaque)` on such a use, which is now reported as unused, and
  `## Forwarded from values` if nothing else needs it.
* Remove the `# Errors` section of a fn that returns nothing or never returns, and describe in prose
  what it does with the errors it handles, if that helps.

A section may also get new findings from taking an `as` clause only for a mapping with [one
target](#the-as-clause), and from forwarding the call of every context in [`anyhow`
fns](#contexts-and-anyhow-fns):

* Drop each `as` clause that lists more than one link, such as
  ``[`insert`]'s errors, as [`Error::Timeout`] or [`Error::PayloadRejected`].``, and name the
  targets in the free text if it helps, as in
  ``[`insert`]'s errors, mapped into [`Error::Timeout`] or [`Error::PayloadRejected`].``. Free text
  must not start with `, as [`. For a conversion or an unresolved mapper, keep one link: the type,
  ``as [`Error`]``, or one variant. In a trait method declaration's contract, move the targets of a
  `Returned directly` bullet into its free text.
* Drop the `as` clause of a mapping with a `return` of another target, with a branch that passes
  the error on or converts it, or with a branch that calls a mapper the rule can't resolve, such as
  `|e| if c { Error::NotFound } else { e.into() }`, beside a mapped join error or a closure passed
  to a mapped call too, as the findings name it.
* In an `anyhow` fn, add a `Forwarded from calls` bullet for each call under `.context(..)` or
  `.with_context(..)`, also one that returns an `Option`, such as
  ``[`std::env::var_os`]'s errors, when `SERVER_URL` isn't set.``, and for the forms that
  [Contexts and `anyhow` fns](#contexts-and-anyhow-fns) lists. Keep an ``[`anyhow::Error`]`` head
  only for the errors that the fn builds with `bail!`, `ensure!` or `anyhow!`, and remove one left
  over by hand, since the rule doesn't report it as stale. For a method call, the finding suggests
  ``[`<type>::method`]``, to be qualified by the method's type or trait.

A section may also get new findings from naming the [builders the rule can't
read](#builders-the-rule-cant-read):

* Re-spell the head of an error that a constructor fn of another file builds, such as
  ``[`ExecutorError`]``, ``[`ExecutorError::IncompatibleVersion`]`` or
  ``[`ExecutorError::incompatible_version`]`` for `Err(ExecutorError::incompatible_version(..))`,
  as ``[`ExecutorError`] returned from [`ExecutorError::incompatible_version`] if ..``, and the
  same for `Status::internal(..)`, `std::io::Error::other(..)`, `anyhow::Error::msg(..)` or
  `syn::Error::new_spanned(..)` in a building position.
* Re-spell the head of an error that a fn of another file or a callable parameter builds, such as
  ``[`Error`] if ..`` for `Err(errors::not_found(id))` or `Err(not_found())`, as
  ``[`Error`] returned from [`errors::not_found`] if ..`` or
  ``[`Error`] returned from `not_found` if ..``, with the head that the finding names, the fn's
  error type where the error is returned without a conversion. A head that named the error's type
  loosely, such as another type's variant, is now stale.
* Re-spell the head of such an error that the file's `From` conversion respelled, such as
  ``[`Error::Db`]`` for `Err(DbError::corrupted(1).into())`, as
  ``[`DbError`] returned from [`DbError::corrupted`], as [`Error`], if ..``, and without the `as`
  clause at a `?`.
* For `.ok_or_else(f)` and `.ok_or_else(&f)` of a callable parameter or a fn of another file,
  remove the `allow(errors-doc-opaque)` now reported as unused (`LNT003`), and `## Forwarded from
  values` if nothing else needs it, and add the bullet that the finding names.
* Reword free text that starts with `returned from` right after a head, such as
  ``[`Error::Empty`] returned from the cache``, now reported as a clause without a callable.

## Known limits and when to suppress

The rule reads syntax, not types. These cases are known to be wrong or incomplete:

* Errors that flow through a variable, other than a binding of a call or of an error that a
  constructor or a resolved helper builds, are opaque. The rule requires no bullet for them, and
  [`errors-doc-opaque`](errors-doc-opaque.md) reports their sites for confirmation. Examples:
  * A variable reassigned after its `let`, such as the `r` of
    `let mut r = first(); if c { r = second(); } r`, or a task handle assigned another handle. A
    call binding assigned a call of the same callee with the same error adaptor, such as the `r`
    of a retry loop that runs `r = attempt();`, keeps forwarding the callee, unless the call is
    given a closure or an async block, such as `retry(|| ..)`.
  * An `Err(..)` bound with `let` and returned later, such as `let r = Err(Error::A); r`.
  * A binding of a `select!` arm, such as the `result` of `result = self.scan() => result?`.
  * A binding of an `if` or a `match` whose branches are different calls, such as
    `let r = if c { a() } else { b() }; r`.
  * A method of an error received as a value, such as `Err(error.in_archive(..))` after
    `if let Some(error) = run.error.take()`.
* A `break Err(..)` value of a loop is neither checked nor an opaque site.
* Whether the file declares a [builder](#builders-the-rule-cant-read) is decided by the call's
  spelling, not by its type: a derived, trait-provided or macro-generated fn of a type of the file,
  such as `Error::default()`, counts as one of another file, and a module-qualified call, such as
  `errors::not_found(..)`, counts as one of the file whenever the file has a free fn of that name,
  in any module, which leaves it a [helper](#helpers) that the rule may not resolve. A method that
  builds an error, such as `reader.corrupt(..)` or `self.invalid(..)`, a `T::new()` of a type
  parameter `T`, a constructor fn bound with `let`, such as `let f = Type::ctor;`, and a same-file
  helper or `let` closure whose value calls a builder of another file keep a head without a clause,
  as before. A callable parameter whose bound's output names a type parameter, such as
  `F: Fn() -> E`, has no declared type at a `?`, so its head isn't checked there, and in a return
  position the fn's error type `E` is required, which rustdoc can't link. A `returned from` clause
  in a trait method declaration's contract isn't compared with anything.
* An old bullet without a `returned from` clause is taken for the first builder whose type its head
  fits, in bullet order, so with several builders and several old bullets the suggestion may land
  on another bullet than the one meant. Each bullet still gets a fitting replacement. Where the
  error's type is unknown, any head that documents nothing else is taken.
* An [error factory](#what-builds-an-error) is read by its value only, through blocks, `if` and
  `match`. A `return` in its body isn't read, so `|| { if c { return Error::A; } Error::B }` builds
  only `Error::B`: write the value as an `if` instead. A mapper's `return` values are targets, as
  [The `as` clause](#the-as-clause) describes, so a `let` closure with a `return` maps into both
  values when it is named in `.map_err(..)`, and builds one when it is called in `Err(..)`. The
  closure given to `.ok_or_else(..)` is read by its value only too. A value that calls an
  error-building helper or another factory isn't a factory, since helpers are resolved one level
  deep. A factory's call inside a wrapping variant, as in `Err(Error::Outer(too_large()))`, builds
  only `Error::Outer`. A closure whose value has a diverging branch, such as `_ => unreachable!()`
  or `panic!(..)`, isn't a factory, and its call is a helper's, as [Helpers](#helpers) describes, so
  its errors aren't required under `Returned directly`. Make every branch an error to have them
  checked. A binding of the factory's name inside the `Err(..)` argument or the `.ok_or_else(|| ..)`
  closure that calls it, such as a `let`, a `match` arm or an `if let` pattern, as in
  `Err(match x { Some(f) => f(), None => f() })`, doesn't hide the factory, so the call is read as
  building the factory's error. Rename the inner binding.
* An adaptor applied to an awaited async block, as in `async { load().await }.await.map_err(..)`,
  also behind a [future wrapper](#future-wrappers), is read as building its mapped errors
  directly, so the fn is told to add ``* [`Error::Io`] if ..`` under `Returned directly` instead of
  ``* [`load`]'s errors, as [`Error::Io`].``. Map the call inside the block instead. In the same
  way, `.collect::<Result<..>>().map_err(..)` maps the errors of `collect`, not of the calls whose
  items it collects.
* Closures and async blocks inside macro bodies, such as those of `select!` arms or `try_join!`
  futures, aren't unwrapped when passed to a call. So an async block or a closure inside `pin!(..)`
  isn't unwrapped when it is passed to a call, and a task that runs one is an opaque site. Use
  `Box::pin(..)` there. Awaited directly or by `try_join!`, run by `block_on(..)` or timed out by
  `timeout(..)`, as in `pin!(async { .. }).await?` or `rt.block_on(pin!(async { .. }))?`, the block
  runs in place.
* A [future wrapper](#future-wrappers) around an async block bound with `let`, as in
  `let f = Box::pin(async { .. }); f.await?`, is an opaque site, as an async block bound with `let`
  is. Await the block in place instead.
* Future wrappers are matched by name, so a fn's own `pin!` is taken as a wrapper, and so is its
  own `boxed()` or `instrument(..)` around a future that the fn runs, as in `x.boxed().await?`.
* An awaited spawn call with several arguments is an untraced task, also when one of them is a
  closure, as in `tokio_retry::Retry::spawn(strategy, || async { .. }).await`, whose closure stays
  nested. A custom `spawn(..)` or `spawn_blocking(..)` with one argument is traced as a task, and a
  `.join()` counts only on a traced handle, so `path.join()` stays a call.
* A join handled through a `match` on the handle, such as `match handle.await { Ok(r) => r, .. }`,
  isn't traced, and neither is a `match` on a bound result of a task that runs a closure or an async
  block, as in `let r = handle.await?; match r { Err(e) => .., Ok(v) => .. }`, nor a binding of a
  timeout's result that still holds the join result, as in
  `let joined = timeout(d, handle).await?; joined??`.
* The `Ok(r)` of a timeout is traced only in a `match` arm, an `if let` or a `while let` directly on
  the timeout. A nested pattern such as `Ok(Ok(v))` or `Ok(Err(e))`, a `let`-`else` such as
  `let Ok(r) = timeout(d, f).await else { .. };`, a `.map(..)` between the timeout and the `match`,
  and a `match` on a binding of the timeout's result aren't traced, so `r` stays an opaque site.
* A plain block, a value that is always `Ok(..)` and an operator expression bound with `let mut`
  aren't followed, and neither is a labeled block, as in `let r = 'b: { .. };`. A `let` of an `if`
  or a `match` with a branch that isn't `Ok(..)`, as in `let r = if c { Ok(1) } else { load() };`,
  is an opaque site, as other `if` and `match` bindings are.
* A plain block bound with `let` whose value leaves through `.context(..)`, `.with_context(..)` or
  `.map_err(f)` isn't run in place, so the value is an opaque site, and the block's `?` sites stay
  the fn's own.
* An operator expression builds the fn's error only in a return position of the fn itself. At a `?`,
  as in `Err(a + b)?`, in a closure, including a `let` closure called by name and one passed to a
  call, in a task, and in an async block of a timeout matched with `Ok(r)`, it stays an opaque site,
  although the type may be fixed there too. A variant of the fn's error type, such as
  ``[`Usage::Over`]``, doesn't document it, as the method form `Err(a.add(b))` allows: name the type
  itself.
* A type's constructor fn bound with `let` is recognized by its spelling, as `Type::ctor` with an
  upper camel case qualifier, so `let load = Config::load; Err(load(x))` is read as building a
  `Config`. A call of the binding at a `?`, as in `load(x)?`, forwards the path instead.
* `.context(x)` and `.with_context(x)` with one argument are read as anyhow's adaptors, also when
  they are another type's methods.
* A `let` closure passed or called by name is unwrapped with the bindings in effect at the call, not
  at its definition. So in `let f = || load(); let f = || { f()?; store() }; f()?`, the inner `f()`
  names the closure being unwrapped, which isn't unwrapped again: it forwards the callee of that
  closure's value, `store`, and `load` isn't required. In the same way, a local binding in effect
  at the call shadows a same-file fn that the unwrapped closure names, and one in effect at its
  definition doesn't.
* A `let` closure called in return positions more than once contributes its errors at its first call
  in the order the rule reads the body, which reads the fn's tail after its statements. So in
  `match x { 0 => inner(1), _ => return inner(2) }` as the tail, the findings are at
  `return inner(2)`.
* A `match` or an `if let` that wraps the error of a call of a `let` closure, as in
  `match inner(1) { Err(e) => Err(Error::Wrap(e)), .. }`, maps only the call in the closure's value,
  as it does for a closure that runs in place, and the closure's other exits aren't required.
* Only `let name = <fn path>;` is taken as a binding of a fn path. An alias of a callable parameter
  or of a `let` closure, such as `let f = cb;` or `let f = attempt;`, isn't followed or reported, so
  a call of it forwards `f`. A binding of a fn path passed by name, as in
  `paths.iter().map(read).collect::<Result<Vec<_>, _>>()`, isn't reported either: it names no
  callee, so the collected value is an opaque site, and a bullet for `fs::read` is stale. A `match`
  on a call of such a binding that passes the error on, as in
  `match read(p) { Err(e) => return Err(e), .. }`, has an opaque site at `Err(e)` beside the call's
  finding. A name that the rule doesn't know as a local binding, such as one that a `select!` arm
  binds, is taken as a fn path when a `let` binds it and the `let`'s name is called.
* An async block bound with `let` and passed to a call by name, as in
  `let fut = async { .. }; call(fut)`, isn't unwrapped: its calls are nested callees, and its errors
  aren't required. Pass the block inline.
* A closure that runs in place under an adaptor that builds errors, such as
  `std::thread::scope(|_| ..).map_err(Error::Io)?`, keeps its sites nested, as described below,
  while a closure passed to any other call under that adaptor is unwrapped.
* Error-building and pass-through helpers called as `self.name(..)`, `async` ones, and pass-through
  helpers given the error of a `let`-`else`, are resolved only as mappers or by their return type.
* A binding of a sink call without a type annotation, such as
  `let ids = items.map(parse).collect::<Result<Vec<_>, _>>(); ids?`, forwards the sink, `collect`,
  instead of `parse`. Apply `?` to the sink itself, which forwards `parse`.
* Helpers and mappers in another file, or more than one level deep, can't be resolved.
* A `From` conversion in another file isn't seen, so an implicit `?` takes no `as`, and an explicit
  conversion is checked only against the fn's error type or `X`, not against the variant it builds.
* The `anyhow` result type is recognized only as [`anyhow` fns](#anyhow-fns) describes. A fn that
  spells it another way, such as through `type Result<T> = anyhow::Result<T>;` or
  `use anyhow::Error;`, keeps the `as` rules of a non-`anyhow` fn.
* Once a callee's errors leave the fn in more than one way, its bullet takes no `as` clause, and
  the free text after it, which may describe the mappings, isn't checked.
* Two ways are the same only when they map by the same kind of mapping into the same targets as
  written: `.map_err(Into::into)` beside `.map_err(E::V)` is two ways, and so are two mappers that
  spell one variant by different paths, such as `E::Io` and `crate::E::Io`.
* Same-named method calls on receivers other than `self`, such as `store.insert(..)` and
  `cache.insert(..)`, are one callee to the rule, whose one finding suggests one
  ``[`<type>::insert`]`` bullet. Bullets with different qualifiers for them, such as
  ``[`Store::insert`]`` and ``[`Cache::insert`]``, aren't second bullets of each other, and each may
  carry the `as` clause of any one of those calls.
* Two bullets are the same callee's only when the file resolves them to the same path, so two
  spellings that it can't equate, such as a re-exported path or one through a glob import, aren't
  reported as second bullets.
* A head for a mapper's target, beside a forward of the same callee that no bullet documents, gets
  its own finding beside the missing one, and both name the same bullet.
* Outside an `anyhow` fn, `Returned directly` takes one bullet per conversion: an error returned
  both unconverted and converted needs two bullets.
* Call bullets are matched by the paths that the file resolves, not by types:
  * The qualifier of a bullet for a method call on a receiver other than `self` isn't checked, so
    ``[`Cache::load`]`` documents `self.store.load(id)`.
  * Any qualified bullet documents `self.f()` of a method that the file doesn't define for the fn's
    own type.
  * A path through a glob import other than `use super::*;`, the prelude, a type parameter, an
    associated type or a macro, and a name bound twice, such as by two `use` items or by a `use`
    item and an item of the same name in another namespace, is unresolved and matched by its last
    two segments only. So `std::fs::read(p)` is documented by ``[`fs::read`]`` under
    `use tokio::fs;`.
  * A rooted bullet, such as ``[`crate::other::check`]``, documents a same-file `check` whenever
    the segments before `check` are module names, since the file's own module path isn't known.
  * A call written with `super::`, such as `super::load(id)`, is compared as written, as `load`.
  * Inline modules of the same name in one file share their names, `#[cfg]` attributes aren't
    read, and a nested fn doesn't see the `use` items of the fn around it.
  * A trait name, or a name that a `use` item imports and the file never names again, links any
    two qualifiers in the second pass, so ``[`Cache::load`]`` documents `Storage::load(id)` under
    `use config::Cache;`.
* A qualified head whose last segment is the name of the fn's own error type, such as
  ``[`sqlx::Error`]`` or ``[`io::Error`]`` in a `Result<T, Error>` fn, is taken as the own type, so
  it is never stale, even beside an opaque site or in a fn that returns no error.
* Query builder types are known only for the `sqlx` fns listed above.
* A spawned task that runs a fn named by an unqualified path that no fn of the file in scope has,
  as in `spawn_blocking(imported_fn)`, is an opaque site, and a bullet for `imported_fn` is stale.
  Qualify the path, or confirm the site.
* A future or a fn passed by name to `timeout(..)` or to a fn that runs a closure in place, such as
  the `fut` of `timeout(d, fut).await??` or the `compute` of `block_in_place(compute)`, isn't seen
  through, so the call forwards `timeout` or `block_in_place`, and the outer `?` of
  `timeout(d, fut).await??` is an opaque site. Pass an async block or a closure, as in
  `timeout(d, async { fut.await }).await??` or `block_in_place(|| compute())`.
* The bindings of `select!` arms don't shadow a same-file fn, so the `load().map_err(wrap)?` of an
  arm `Some(wrap) = rx.recv() => ..` maps into what the file's `wrap` builds. Rename the binding.
* The scope of an unqualified name is read from the file's inline modules only. A fn of a module
  around the calling fn is in scope without a `use super::*;`, and a `use` of a nested module's fn,
  as in `use inner::wrap;`, isn't followed, so such a name is resolved as one that the file doesn't
  declare. A fn item declared in another fn's body is in scope in its whole module.
* An error that a closure passed to a call builds and the call's adaptor maps, as in
  `retry(|| Err(Outer::V(Inner::X))).map_err(Error::A)?`, is named by its outermost constructor
  with the adaptor's `as` clause, ``[`Outer::V`], as [`Error::A`]``. A bullet that names an inner
  value with that `as` clause, such as ``[`Inner::X`], as [`Error::A`]``, isn't recognized as one
  for the error, since its `as` clause names the mapping's target, not the error. The error is
  reported as missing at the closure's `Err`, and the bullet as data of ``[`Outer::V`]``, without
  the suggestion that an inner-first bullet gets.
* A head that names data of an error the fn builds is kept, and isn't reported, when the data is
  bound with `let` first, as in `let cause = Inner::X; Err(Outer::V(cause))`, passed through a
  call, a method or a macro, as in `Err(Outer::V(pick(Inner::X)))`, or written in a constructor
  that the fn builds as no error anywhere, such as the `Wrap::W(..)` of `stash(Wrap::W(Inner::X))`.
  The body writes the path somewhere that could be an error, as [Stale `Returned directly`
  bullets](#stale-returned-directly-bullets) describes. Remove such a bullet by hand.
* A call of a closure's own parameter inside a closure that is part of the fn, such as the `cb()` of
  `let run = |cb: &dyn Fn() -> Result<..>| cb(); run(&|| load())`, forwards `cb`, which no bullet
  can link. Call the fn that the passed closure calls directly, or suppress the statement with an
  `allow(errors-doc)` whose reason names the errors.
* A mapping's targets that the rule can't name, the branches that pass the error on, convert it,
  call a mapper the rule can't resolve, or are a literal, count as one target together, and a
  conversion's target isn't named. So `|e| if c { e.into() } else { Other::from(e) }` takes one `as`
  link, which isn't checked, although it converts into two types, and a finding lists such a branch
  as `mapped another way` rather than by its type.
* A branch that the rule can't read as a value, such as a `loop` whose `break` gives the value or a
  macro that builds it, is a target that the rule can't name, so it may take away an `as` clause
  that is right.
* When more than one same-file fn may be a mapper's callee, such as the same-named fns of an
  inherent impl and a trait impl of the fn's type for `.map_err(Self::classify)`, their targets are
  counted together.
* A closure mapper that builds an error or passes its parameter on, such as
  `|e| if c { Error::A } else { e }`, takes no `as` clause, and `Error::A` needs no bullet of its
  own, while a same-file [pass-through helper](#pass-through-helpers) that does the same forwards
  the call unmapped and returns `Error::A` directly, which needs a `Returned directly` bullet.
* In an [`anyhow` fn](#anyhow-fns), a context on a call that returns an `Option` is a forward of the
  call, whose bullet stands for the `None` case, as [Contexts and `anyhow`
  fns](#contexts-and-anyhow-fns) describes, and an ``[`anyhow::Error`]`` head left over from an
  earlier version of the rule isn't reported as stale. Remove it by hand.
* A closure written in place in `.map_err(..)` doesn't hide the fn's bindings of its parameters'
  names, as an [error factory](#what-builds-an-error) does. So `load().map_err(|e| Error::Wrap(e))?`
  after `let e = Error::A;` maps into `Error::A`, where `load().map_err(wrap)?` with
  `let wrap = |e| Error::Wrap(e);` maps into `Error::Wrap`. Name the parameter apart from the fn's
  bindings.
* Return types are recognized by name only. An alias that doesn't end with `Result` isn't checked.
* A closure that runs in place, or a `let` closure called by name, keeps its `?` sites and `return`s
  to itself, and their errors aren't required, when its call isn't itself in a return position.
  Examples:
  * Its result is bound with `let` and passed on by a `match` or an `if let`:
    `let result = (|| ..)(); if let Err(e) = result { return Err(e); }`.
  * Its call is under `.context(..)`, `.with_context(..)` or `.map_err(..)`, as in
    `(|| ..)().context(..)?` or `inner(1).context(..)?`, or the value of `let result = inner(1);`
    leaves the fn under one, as in `return result.context(..)`. Only the call in the closure's value
    is required. A `let` closure passed by name to a call under such an adaptor is unwrapped
    instead, as [Closures passed to a call](#closures-passed-to-a-call) describes.
* An adaptor where the value of `let result = (|| ..)();` leaves the fn, as in
  `return result.context(..)`, is ignored, so the closure's errors are required unmapped.
* The tail of a block is taken as leaving the fn even when the block is the value of a `let`, so
  a closure that runs in place or a `let` closure called by name whose result is bound inside it,
  as in `let r = { let s = inner(1); s }; if let Err(e) = r { .. }`, is part of the fn, and its
  errors are required although the fn handles them. Bind the call to `r` directly.
* An `async` `let` closure, or one whose body is an async block, also behind a [future
  wrapper](#future-wrappers), as in `|| async { .. }.boxed()`, isn't run by its call, so the call
  forwards only the callee of the closure's value.
* Any fn whose last segment is `scope` or `block_in_place` and whose only argument is a closure is
  treated as running it in place.
* When the rule skips test code, out-of-line `#[cfg(test)]` modules declared with `#[path]`, or
  inside an inline module of the parent, are checked as non-test code.
* A trait impl method's same-name call through `Self::`, its type or `self.` is matched to an
  inherent fn of the file by the last segment of the impl's type only, and receiver kinds are
  ignored. Inherent impls in `#[cfg(test)]` code count too. So an inherent `submit` of an unrelated
  `Client` in a nested module, or a test-only inherent `submit`, makes the call of a non-test trait
  impl a forward, and the call of a `Box<Client>` impl is an optional forward although it is
  recursion.
* A function that takes a fallible closure, and whose result the fn returns, is assumed to pass the
  closure's errors on unchanged, as [Closures passed to a call](#closures-passed-to-a-call) states.
  When the function wraps, replaces or swallows them, suppress the findings of that call with a
  statement-level `allow(errors-doc)` whose reason says what the function does, and document the
  errors that really leave the fn.
* A closure passed to such a function whose value is a call that can't fail, but whose return type
  the file doesn't declare, such as the comparator of
  `items.binary_search_by(|item| item.id.cmp(&id)).map_err(..)` or the `|x| x.len()` of
  `run(|x| x.len())`, is unwrapped all the same, so the rule asks for a bullet for the call, such as
  ``[`cmp`]'s errors``, or for the closure's return type. Declare it, as in
  `|item| -> Ordering { item.id.cmp(&id) }`, as [Closure values](#closure-values) describes.
* Return types are read from the file's syntax only. A method on a receiver other than `self`, a
  trait method, a fn of another file and a macro have none, so a closure value that calls one is an
  exit. An inherent fn is matched by the last segment of its impl's type, so a same-named type in
  an inline module counts too, and `self.name(..)` is read as the file's inherent method of that
  name, although a trait method may be the one called. A `Result` alias that another file declares
  under a name that doesn't end with `Result`, such as an imported `Outcome`, is read as no
  `Result`, so a closure value declared to return it is no exit. Import it under a rename, as in
  `use crate::Outcome as LoadOutcome;`, which the rule reads as a type that may be a `Result`.
* An async block passed to a call, and a closure whose body is one, can't declare the return type
  of their value, so the value call needs a bullet when the rule can't read its return type.
* `X::from(v)` as a closure's value is a [conversion](#conversions) of `v`, not a call, so
  `|| HookContext::from(id)` adds nothing.
* The finding of a closure value is at its call in the closure, so a statement-level
  `allow(errors-doc)` that covers it covers the outer call's findings too.
* A call of a path whose last segment is in upper camel case is read as a constructor by its
  spelling, so as a closure's value it is no exit, without a finding, also when it calls a fn named
  in upper camel case, a `const` fn pointer such as `HOOK(id)`, or a variant of an enum that wraps
  a `Result`.
* A constructor inside another call, such as `|| Box::new(Error::NotFound(id))`, is read as a call
  whose return type the rule can't read. Declare the closure's return type.
* The names that an `if let` or a `while let` binds, and the name of an `r @ Ok(..)` arm, aren't
  bound to the matched call, so their uses keep their own reading: under an adaptor that builds
  errors, the adaptor's target is returned directly, and a plain use is an opaque site. So are the
  uses of an arm's name when the rule can't name the matched callee, as in
  `match (self.f)() { .. }`.
* After an arm that takes every error, a plain `r => r?` arm still forwards the matched call, while
  any other use of `r` is no error source.
* A bare name pattern, such as `CLOSED => ..`, is read as a binding of the whole value, even when it
  names a constant or a unit variant.
* Only a missing return type, `()`, `!` and an `impl Future` of one of them show that a fn can't
  fail. An alias of `()`, a boxed future such as `Pin<Box<dyn Future<Output = ()>>>` and an
  `impl Future` without an `Output` aren't checked, and neither is a misspelled `# Errors:` header
  on such a fn.

When the rule is wrong for a fn, suppress it with a reason, rather than bending the docstring. A
user-facing facade over private items, such as a public fn that forwards a crate-private client
whose errors its readers can't see, documents every error a caller can receive. That documentation
doesn't follow the format's classification, so the fn disables the rule with `allow-item`:

```rust
// yscope-linter: allow-item(errors-doc): `Client` is crate-private, so this lists the errors callers
// receive
/// Submits a job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError::JobNotFound`] if no job has the given ID.
/// * [`ClientError::Transport`] if the transport fails.
pub fn submit(&self, job: Job) -> Result<(), ClientError> {
    self.client.submit_job(job)
}
```

An own-line `allow` above the fn's docstring, or anywhere from its first attribute or doc line
through its `fn` line, covers every finding of the fn. An own-line `allow` above a statement in the
body covers every finding of the statement, such as the `?` at the end of a multi-line chain. A
trailing `allow` covers the findings on its line. Neither confirms an opaque site, which
[`errors-doc-opaque`](errors-doc-opaque.md#confirming-a-site) confirms one statement at a time. See
[Suppression comments](../suppression.md).
