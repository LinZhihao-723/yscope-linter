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
> This format replaces the `Returns an error if:` list with its
> ``Forwards [`f`]'s return values on failure.`` bullets. A section in the old format gets one
> finding that says how to migrate it; see [Migrating from the old
> format](#migrating-from-the-old-format). The format is phase A of
> [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23). The parts that
> phases B and C change are listed in [Pending: phases B and C](#pending-phases-b-and-c).

## Contents

* [Which fns are checked](#which-fns-are-checked)
* [The section format](#the-section-format)
* [Errors returned directly](#errors-returned-directly)
* [Errors forwarded from calls](#errors-forwarded-from-calls)
* [How calls and errors are matched to bullets](#how-calls-and-errors-are-matched-to-bullets)
* [The reverse checks](#the-reverse-checks)
* [Diagnostics](#diagnostics)
* [Migrating from the old format](#migrating-from-the-old-format)
* [Pending: phases B and C](#pending-phases-b-and-c)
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

These fns are not checked:

* A fn without an `# Errors` section. A docstring whose header is `# Errors:`, with a colon, gets a
  finding that asks for `# Errors`.
* A fn whose return type isn't a `Result` path, such as `Option<T>`, an alias that doesn't end with
  `Result` (`Fallible<T>`), `Pin<Box<dyn Future<..>>>` or `Poll<Result<..>>`.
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
* `.context(..)` and `.with_context(..)` forward their receiver's call without `as`, as [Contexts
  and `anyhow` fns](#contexts-and-anyhow-fns) describes;
* `From` conversions of the file are never applied: `?` and `.into()` turn every error into
  `anyhow::Error`.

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

A section with both, with any other prose, with another subsection, or with a forwarded call under
`Returned directly` is reported. A section in the old format gets the old-format finding, worded for
a contract. Whether an implementation's errors match the declaration's contract isn't checked:
implementations are usually in other files.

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
* `Returns an error if:` before the subsections, and a bullet before the first subsection, which
  documents nothing.

Prose before the first subsection is allowed and ignored, except in a
[trait method declaration](#trait-method-declarations). Within a subsection, only top-level bullets
are read. Other paragraphs, sub-bullets, deeper headers and link reference definitions are allowed
and ignored.

A section without a subsection of a known title that starts with `Returns an error if:`, or has
bullets, is in the old format. It gets one finding, and its bullets document nothing, so it gets no
other finding until it is migrated, even when it has another subsection, such as `## Notes`. See
[Migrating from the old format](#migrating-from-the-old-format).

A section of prose only, without subsections, documents nothing. It is accepted in a fn whose body
has no error source at all, where it states that the fn never fails, for example to satisfy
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
/// * [`X::V`], as [`E::A`] or [`E::B`], if <condition>.
```

* A bullet starts with a link to the error it documents, its head. One error per bullet: two
  variants with the same condition get two bullets.
* An `as` clause, `, as ` followed by links joined by ` or `, names what the error is converted or
  wrapped into. See [Conversions](#conversions).
* What follows the head or the `as` clause is free text, which isn't read: ` if ..`, ` when ..`,
  ` for any other error.`, or `:` with condition sub-bullets. The links in it document nothing.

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
/// * [`f`]'s errors, as [`E::A`] or [`E::B`].
/// * [`f`]'s errors, except [`E::NotFound`], which it handles.
```

* A bullet starts with a link to the function, or a code span that names a parameter of the fn,
  which can't be linked, followed by `'s errors`. A macro is named with its `!`, such as
  ``[`write!`]'s errors``, and a link to `write` doesn't name the macro `write!`, nor the other way
  round. One function per bullet. A code span that names
  no parameter is reported, and is told to link the function.
* An `as` clause, `, as ` followed by links joined by ` or `, names what the function's errors are
  mapped into. It is required for an explicit mapping, and rejected otherwise. See [The `as`
  clause](#the-as-clause).
* Then the bullet ends, with or without a `.`, or continues with free text after a comma, which
  isn't read, such as `, except ..`, `, when ..` or `, if:` with sub-bullets.
* Bullets without `as` come first, then bullets with `as`.
* A function forwarded with two different mappings gets two bullets, and the same bullet twice is
  reported.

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

This subsection documents the errors of [opaque sites](#spawned-tasks-and-other-opaque-sources):
values whose source the rule can't name, such as `res?` on a variable. Its bullets can't be matched
to sites without types, so `errors-doc` doesn't read them: any content is accepted, and a reviewer
checks it. The sites themselves are reported by [`errors-doc-opaque`](errors-doc-opaque.md) until a
statement-level `allow` confirms them.

```text
/// * <what the value is>'s errors[, as [`E::V`]][, <when>].
```

Whether the subsection must be present is [pending](#pending-phases-b-and-c): today it is neither
required nor reported, except as the fix that the no-subsection finding suggests for a prose-only
section of a fn whose only error sources are opaque.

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
* A constructor call `Type::ctor(..)`, such as `Status::internal(..)` or
  `syn::Error::new_spanned(..)`. A head `Type`, `Type::Ctor` or `Type::ctor` documents it.
* A variant wrapped in another, such as `Err(Outer::Inner(InnerError::Variant))`. See
  [Conversions](#conversions).
* A conversion of one of these with `.map_err(..)`, such as
  `Err(Error::Variant).map_err(Into::into)?`, which returns the variant as `Err(Error::Variant)?`
  does.
* The anyhow macros `bail!`, `ensure!`, and `anyhow!` or `format_err!` inside `Err(..)`. A head
  `anyhow::Error` documents them, in one bullet with condition sub-bullets or in one bullet per
  condition.
* A call of a closure bound with `let` whose value builds one of these, such as `internal(..)` after
  `let internal = |reason| Err(Error::Internal { reason });`.
* A name that a `let` of a `match` arm, an `if let` branch or a closure's body binds to one of
  these, also when the arm's pattern or the closure's parameter binds the same name, such as
  `Some(e) => { let e = Error::Missing; Err(e) }`.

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

### Conversions

An error converted on its way out is documented in the converted form, ``[`X::V`], as [`E`]``:

* An explicit conversion, such as `Err(DbError::Corrupted.into())`, `Err(Error::from(x))` or
  `Err(Box::new(x))`, converts into the fn's own error type `E`. The `as` clause names `E`, or any
  variant of `E`, which a `From` impl in another file may build. A conversion of an error of type
  `E` already, such as `Err(Error::A.into())`, converts nothing and takes no `as`.
* A conversion into a type that the rule can't name, because the fn's error type isn't a plain
  path, such as `DbResult<T>`, still needs an `as` clause with a link, whose target isn't checked.
* A variant wrapped in another one, such as `Err(Outer::V(Inner::X))`, is documented by
  ``[`Inner::X`], as [`Outer::V`]``, or by the wrapper itself, ``[`Outer::V`]``.
* An implicit conversion through `?`, such as `Err(DbError::Corrupted)?`, takes no `as`: the rule
  can't check it.
* When the same file declares the conversion, with a `#[from]` field or an `impl From<S> for T`
  whose `from` builds variants of `T`, the converted variant documents the error, without `as`. The
  error it is converted from documents it too, also without `as`, and a bullet with an `as` clause
  is told to name the converted variant. In an [`anyhow` fn](#anyhow-fns), the file's conversions
  are never applied.

```rust
/// Loads the state.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`DbError::Corrupted`] if the DB state is corrupted.
/// * [`Error::Locked`], as [`Error`], if another process holds the DB.
/// * [`Inner::Missing`] if the state is missing.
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
example.rs:9:1: DOC002 errors-doc: `load_state` returns [`Inner::Missing`] directly, wrapped in [`Outer::State`], but its bullet has no `as` clause; write "* [`Inner::Missing`], as [`Outer::State`], if ..."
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

A call to a helper fn of the same file inside `Err(..)` is resolved one level deep. The helper's
tail and `return` expressions give the errors, and each needs a bullet under `Returned directly`.
The helper returns an error, not a `Result`, so it can't fail, and a bullet for it under
`Forwarded from calls` documents nothing:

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

A helper that can't be resolved, such as one in another file, makes the error unknown, which relaxes
the [reverse checks](#the-reverse-checks). So does a method of a variable bound to a call, of a
parameter or of a field of `self` that isn't a conversion, an error adaptor or a value method, such
as `Err(reader.corrupt(..))` or `.ok_or_else(|| reader.corrupt(..))`, which the rule treats as a
helper too. A helper fn in `.ok_or(helper(..))`, `.ok_or_else(|| helper(..))` and a block-bodied
`.ok_or_else(|| { ..; helper(..) })` is resolved the same way, so one that can't be resolved, such
as `crate::error::builder(..)` in another file, is such an error too. The error still needs a
bullet:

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
* A call of a closure bound with `let`, which forwards the call in the closure's value, after the
  same peeling. So `let create = |d| create_dir_all(d).context(".."); create(a)?` forwards
  `create_dir_all`.
* A `match` arm or an `if let` that passes the error on, as the `match` on `self.start(..)` below
  does, also when the `match` or the `if let` is on a binding of a call, such as `match &result`
  after `let result = call();`. So do `Err(e @ Error::A(..))`, a guarded arm `Err(e) if c => ..`,
  `Err(e.clone())` and `Err(e)?`. `Err(e.into())`, `Err(X::from(e))`, `Err(E::V(e))`,
  `Err(e.context(..))`, `Err(e).with_context(..)` and `Err(e).map_err(f)` map the call's error as
  [The `as` clause](#the-as-clause) describes. Any other method of the error, such as
  `Err(e.in_archive(..))`, maps the call's error with a mapper the rule can't resolve. The arm's
  `Err(e)` forwards the call anywhere in the arm, also from a nested `if` or `else` branch or an
  inner `match` arm, such as `Err(e) => if eof { Err(e) } else { Ok(0) }` or
  `Err(e) => match e.hint { None => Err(e), .. }`.
* The error of a `let Err(e) = call() else { .. };`, and of a binding of a `match` that keeps the
  error and diverges otherwise, such as
  `let e = match call() { Ok(v) => return Ok(v), Err(e) => e };`, when `Err(e)` returns it later.
* A binding of a `match` that keeps the call's `Result` and diverges otherwise, such as
  `let r = match call() { Err(e @ Error::A) => return Err(e), r => r };`, which binds `call`.
* A catch-all arm of a `match` on a call, or on a binding of one, that returns its binding in a
  return position, such as
  `match fs::remove_file(p) { Err(e) if e.kind() == NotFound => Ok(()), r => r }` at the fn's tail,
  or `r => r?` anywhere. After an arm without a guard that takes every error, such as `Err(_)` or
  `Err(e)`, the catch-all arm only sees `Ok` values, so it forwards nothing, and its binding is an
  [opaque source](#spawned-tasks-and-other-opaque-sources) as on any other `match`. The same holds
  for the `match` of a `let` that keeps the call's `Result`.
* `.clone()` of a call or of a binding of one: `let r = call(); r.clone()?`.
* A method of `self` that the file defines, even when its name is a value method's, such as
  `self.expect(b':')?`, and an awaited `.collect()`, such as `body.collect().await?`.
* An in-place scope bound with `let` whose value is returned later, such as
  `let result = async { plan().await?; Ok(()) }.await; result`, which forwards `plan`. The value may
  leave through `.context(..)`, `.with_context(..)` and the methods below that keep the receiver's
  error, but not through `.map_err(f)`, which maps the scope's errors: then the scope stays nested,
  as an in-place scope under `.map_err(f)` without the `let` does.
* An awaited callable parameter, such as `fut.await?` with
  `fut: impl Future<Output = Result<..>>`, which forwards `fut`.
* `.map_err(f)`, `.context(..)` and `.with_context(..)`, which map the call's error. See [The `as`
  clause](#the-as-clause).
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
example.rs:10:45: DOC002 errors-doc: `run` forwards errors from `plan`, but `Forwarded from calls` has no bullet for it; add "* [`plan`]'s errors."
example.rs:12:21: DOC002 errors-doc: `run` forwards errors from `skip`, but `Forwarded from calls` has no bullet for it; add "* [`skip`]'s errors."
example.rs:15:11: DOC002 errors-doc: `run` forwards errors from `execute`, but `Forwarded from calls` has no bullet for it; add "* [`execute`]'s errors."
example.rs:16:16: DOC002 errors-doc: `run` forwards errors from `start`, but `Forwarded from calls` has no bullet for it; add "* [`start`]'s errors."
example.rs:20:76: DOC002 errors-doc: `run` forwards errors from `parse_id`, but `Forwarded from calls` has no bullet for it; add "* [`parse_id`]'s errors."
example.rs:21:10: DOC002 errors-doc: `run` forwards errors from `finish`, but `Forwarded from calls` has no bullet for it; add "* [`finish`]'s errors."
```

### The `as` clause

The `as` clause describes an explicit, syntactically visible mapping of the callee's error, and the
rule checks its targets against the mapping:

| Code | `as` |
| --- | --- |
| `call()?`, a tail `call()`, `Err(e) => Err(e)` (an implicit `From` through `?`, or none) | none |
| `.map_err(E::V)`, `.map_err(\|e\| E::V(e))`, `Err(e) => Err(E::V(e))`, `.or_else(\|e\| Err(E::V(e)))` | ``as [`E::V`]`` |
| a closure mapper that builds several variants | ``as [`E::A`] or [`E::B`]`` |
| `.map_err(Into::into)`, `.map_err(From::from)`, `.map_err(Box::new)`, `\|e\| e.into()`, `Err(e) => Err(e.into())` | ``as [`E`]``, the fn's error type, or variants of it |
| `.map_err(X::from)`, `\|e\| X::from(e)`, `Err(e) => Err(X::from(e))` | ``as [`X`]``, or variants of it |
| `.map_err(\|e\| e)` | none |
| `.context(..)`, `.with_context(..)`, `Err(e.context(..))`, `Err(e).context(..)`, `Err(anyhow!(e))`, `bail!(e)` in a non-`anyhow` fn | ``as [`anyhow::Error`]`` |
| the same in an [`anyhow` fn](#anyhow-fns) | none |
| a mapper the rule can't resolve, such as a fn in another file or a fn qualified by a module, `.map_err(other::to_status)` | ``as [..]`` with at least one link, whose targets aren't checked |

An implicit conversion through `?` gets no `as`, because the rule can't check it: it would need the
callee's error type and the `From` impls in other files. A mapping the reader should see is written
explicitly in the code, `.map_err(|_| ClientError::MalformedData)?`, which needs the `as` and is
checked.

A target spelled as the mapper spells it is accepted, and so is the variant that a `From` conversion
of the same file builds from it. A target that isn't a link, such as a literal `[..]`, gets a format
finding.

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
example.rs:14:15: DOC002 errors-doc: `run` forwards errors from `load`, but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors."
example.rs:15:36: DOC002 errors-doc: `run` maps errors from `load` into [`Error::Load`], but `Forwarded from calls` has no bullet for it; add "* [`load`]'s errors, as [`Error::Load`]."
```

This section documents each of them:

```rust
/// Runs the job.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load`]'s errors.
/// * [`serialize`]'s errors, as [`Error::Serialization`].
/// * [`compress`]'s errors, as [`Error::Compression`].
/// * [`send`]'s errors, as [`Status`], which `to_status` maps them into.
/// * [`store`]'s errors, as [`Error`].
/// * [`load`]'s errors, as [`Error::Load`].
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

### Contexts and `anyhow` fns

In an [`anyhow` fn](#anyhow-fns), `.context(..)` and `.with_context(..)` forward their receiver's
call without `as`, since every error is an `anyhow::Error` already. On an `Option`, they turn a
`None` into an error that the fn builds, but syntax can't tell an `Option` receiver from a `Result`
one. So when the receiver is a call, either a bullet for the call under `Forwarded from calls` or an
``[`anyhow::Error`] if ..`` bullet under `Returned directly` documents it:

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

Outside an `anyhow` fn, they map the call's error into `anyhow::Error`, which the bullet names:
``* [`connect`]'s errors, as [`anyhow::Error`].``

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

A closure passed to a function is different when the function returns the closure's result. Then the
errors the closure builds leave the fn through that call. Either a bullet for the function under
`Forwarded from calls` or a bullet for each of those errors under `Returned directly` documents it.
This either-or is [pending](#pending-phases-b-and-c):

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
    retry(3, || {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        Ok(())
    })
}
```

```console
$ yscope-linter example.rs
example.rs:10:5: DOC002 errors-doc: `run` forwards errors from `retry`, whose closures return [`Error::Closed`], but `# Errors` documents neither; add "* [`retry`]'s errors." under `Forwarded from calls` or "* [`Error::Closed`] if ..." under `Returned directly`
```

A call that gets a closure or a fn path is also documented by a bullet for the function the closure
calls. So `call_with_retry(cfg, || async move { client.start_job(req).await })` is documented by
``[`Client::start_job`]'s errors.`` The closure's value is peeled as in [What
forwards](#what-forwards), so `call_with_retry(cfg, || start(r).context(".."))` is documented by a
bullet for `start`.

An async block that the fn awaits directly, such as `async { .. }.await?`, runs in place too: its
`?` sites, `return`s and value are the fn's own, and its value leaves the fn where the `.await`
does. So `async { load().await?; Ok(()) }.await?` forwards `load`. Its opaque sources relax the
reverse checks only through a `?` on the block, and only if the block has an opaque source, error or
site of its own, as [Spawned tasks and other opaque
sources](#spawned-tasks-and-other-opaque-sources) describes.

A closure that runs in place is part of the fn when the call's value leaves the fn, in a return
position. Its value is the call's value, so its `?` sites, `return`s, anyhow macros and value are
checked as the fn's own. Its value and `return` values leave the fn where the call does, so a `?`
after the call converts them with `From`, as it converts the call's value. Two kinds of closures run
in place, unless the closure is `async` or its body is an `async` block:

* The only argument of a fn whose last segment is `scope` or `block_in_place`, such as
  `std::thread::scope(|scope| ..)` and `tokio::task::block_in_place(|| ..)`.
* A closure called on the spot, `(|| ..)()`.

The call has no errors of its own, so a ``[`std::thread::scope`]'s errors.`` bullet is reported as
stale, and the closure's callees are asked for instead.

The `?` sites of closures passed to `std::thread::spawn`, `tokio::spawn`, `scope.spawn(..)` and
other functions that run them elsewhere stay the closure's. So do those of a closure called on the
spot whose result the fn handles, as the `cleanup` below:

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

### Spawned tasks and other opaque sources

Some errors leave the fn from a source the rule can't name. Each place where one does is an opaque
site:

* `?` on a variable or a field, such as `self.pending?`, or on an index or a dereference.
* An awaited task handle, such as `handle.await?` after `let handle = tokio::spawn(..)`.
* The outer `?` of `x??`, except for `timeout(..)`, and a returned `x?`, such as a tail
  `handle.await.map_err(Error::Join)?` or `return outer()?;`, whose value is the `Result` inside
  `x`. A returned `Err(..)?` is none, since its `?` always returns the error.
* A future of `try_join!` that isn't a call, a macro or an async block, and a `select!` or a
  `try_join!` at a `?` whose arguments the rule can't parse.
* A `?` inside a macro whose arguments the rule can't parse, such as `sqlx::query!(.. load()?)`.
* `Err(e)` of a value, such as `Err(error)` or `Err(error.into())`, and a call whose callee can't be
  named, such as `(self.callback)(..)?`.
* `.map_err(f)`, `.context(..)` or `.ok_or_else(f)` on a value, where the rule can't resolve what it
  builds.

These need no bullet under `Returned directly` or `Forwarded from calls`: their errors go under
[`Forwarded from values`](#forwarded-from-values). Each site is reported by
[`errors-doc-opaque`](errors-doc-opaque.md), which a reviewer answers by confirming the site with a
statement-level `allow` once its errors are documented, also in closures and async blocks. Until
[phase B](#pending-phases-b-and-c), they also relax the reverse checks:

* A bullet under `Forwarded from calls` for a function that the body mentions is kept.
* A head under `Returned directly` that names an error type rather than a variant, such as
  `tokio::task::JoinError`, is kept.

An opaque site in an async block that the fn awaits directly, or in an in-place scope bound with
`let`, relaxes them only through a `?` on the block or a use of the binding, and only if the block
or the scope has an opaque site of its own. A returned `x?` and a returned index or dereference
relax nothing. `Ok` and `Some` passed as a callable whose value a method may return, such as the
`Ok` of `o.map_or_else(|| Err(Error::A), Ok)` or of `call().and_then(Ok)`, build no error, so they
are no opaque sites, but they relax the reverse checks as one does.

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
    // yscope-linter: allow(errors-doc-opaque): the join error and `upload`'s are documented
    handle.await??;
    Ok(())
}
```

A literal or a message built in place, such as `Err(())`, `Err(format!(..))` or
`Err("closed".to_owned())`, is no opaque site: its source is the site itself, and there is no error
to name. Neither is a `?` in a quasi-quoting macro such as `quote!`, whose `#f(input)?` is code that
the macro builds.

### Pass-through helpers

A helper of the same file that returns the error it is given, unchanged, passes the callee's error
on. In this example, `classify` returns its `error` parameter when it isn't `Error::Sql`, so the fn
forwards `insert`, and returns `Error::PayloadRejected` directly:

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
* A leading `::`, `crate`, `self` and `super` are dropped.
* `<T as Trait>::f` becomes `Trait::f`.
* A qualifier that is a type parameter of the fn or its impl, such as `T` in `T::new`, is dropped.

Two paths match when both of these hold:

* Their last segments are equal.
* If both have a qualifier, the second-to-last segment, the qualifiers are equal. `Self`, the impl's
  type and the implemented trait are equal to each other inside an impl.

So:

* A method call has no qualifier. So a bullet for `Store::load` or `load` matches
  `self.store.load(id)`.
* An unqualified bullet matches any qualifier. A bullet for `load` matches `Storage::load(id)`.
* A bullet for `Cache::load` doesn't match `Storage::load(id)`.
* In a method chain such as `collection.find(filter).with_options(options).await?`, the last method
  and the earlier methods of the chain all match. The call at the root of the chain doesn't.

The same rules match the targets of an `as` clause with the errors of the mapping, but types are
matched strictly. An error counts as already of a conversion's target type, an `as` target counts as
naming that type or one of its variants, and an `as` target counts as naming `anyhow::Error`, only
when both paths name the same type: after a one-segment name that the file doesn't declare is
resolved through the file's `use` items, both are unqualified or both have the same qualifier. So a
local `Error` converted into `anyhow::Error`, or `db::Error::Corrupted` converted into a local
`Error`, needs its `as` clause, and ``, as [`Error`]`` doesn't document a conversion into
`anyhow::Error`.

```rust
/// The errors of a run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotFound,
}

/// Runs the job.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::NotFound`] if the job doesn't exist.
pub fn run() -> anyhow::Result<()> {
    Err(Error::NotFound.into())
}
```

```console
$ yscope-linter example.rs
example.rs:14:1: DOC002 errors-doc: `run` returns [`Error::NotFound`] directly, converted into [`anyhow::Error`], but its bullet has no `as` clause; write "* [`Error::NotFound`], as [`anyhow::Error`], if ..."
```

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
example.rs:7:1: DOC002 errors-doc: "[`Cache::load`]'s errors" names a function whose errors `run` never forwards
example.rs:9:26: DOC002 errors-doc: `run` forwards errors from `Storage::load`, but `Forwarded from calls` has no bullet for it; add "* [`Storage::load`]'s errors."
```

When no exact match exists, a second pass also accepts different qualifiers that the file links:

* A trait that the file declares or implements, or that a `use` item imports and the file never
  names again. This covers a trait imported only to call its methods.
* A rename, `use X as Y`, or an alias, `type Y = X`.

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

Methods of `sqlx` query builders are qualified by the builder's type. The builder fns are `query`
and `query_with` (`Query`), `query_as` and `query_as_with` (`QueryAs`), and `query_scalar` and
`query_scalar_with` (`QueryScalar`). The type passes through `.bind(..)` and `.persistent(..)`:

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
example.rs:7:1: DOC002 errors-doc: "[`sqlx::query::Query::fetch_one`]'s errors" names a function whose errors `count` never forwards
example.rs:9:77: DOC002 errors-doc: `count` forwards errors from `QueryScalar::fetch_one`, but `Forwarded from calls` has no bullet for it; add "* [`QueryScalar::fetch_one`]'s errors."
```

The fix is ``[`sqlx::query::QueryScalar::fetch_one`]'s errors.``

## The reverse checks

The section must not document what the body doesn't do. These checks apply to the bullets of
`Returned directly` and `Forwarded from calls`, never to prose or to `Forwarded from values`. A
bullet with a format finding, or in the wrong subsection, gets no other finding.

### Stale `Returned directly` bullets

A bullet under `Returned directly` is stale when its head names no error that the body builds or
mentions:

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

A head is never stale in these cases:

* It names the fn's own error type, such as `Error` in a `Result<T, Error>` fn, or `anyhow::Error`
  in an [`anyhow` fn](#anyhow-fns).
* The body maps an error with a mapper the rule can't resolve. This relaxation is
  [pending](#pending-phases-b-and-c).
* The body has an opaque source, and the head names an error type rather than a variant, such as
  `tokio::task::JoinError`. This relaxation is [pending](#pending-phases-b-and-c) too.

A variant that a call's error is mapped into, such as the `X::InvalidId` of `.map_err(X::from)`, is
documented by the call's bullet with an `as` clause, not by a head: a head for it is stale. So is a
head for an error that a mapper spells, such as the `Error::Sql` of `.map_err(Error::Sql)`, when the
call has its bullet: the finding names the bullet that documents it. Without the call's bullet, the
head is in the [wrong place](#wrong-placement).

A head that names a function the body forwards, such as ``[`load`] if loading fails``, is never an
error. Next to the call's bullet it is reported for removal; without it, it is in the wrong place.

### Bullets that document nothing

A bullet paired with an error or a call of the body still documents nothing when its `as` clause
fits none of the ways the body maps it. Each mapping of a call needs its own bullet, so a second
bullet for an unmapped call, or one for an unconverted error, is reported for removal:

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
example.rs:8:1: DOC002 errors-doc: "[`load`]'s errors, as [`Error::Load`]" documents nothing: `run` forwards errors from `load` without mapping them explicitly; remove the bullet
```

When no bullet of a call fits, the first one is reported for its `as` clause instead, as
[The `as` clause](#the-as-clause) shows.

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

A bullet is kept in these cases:

* The function is forwarded inside a closure or an `async` block of the body, such as the `upload`
  of `self.spawn_body(async move { upload().await?; Ok(()) })`.
* It names, in a code span, a callable parameter of the fn that the body mentions.
* It names the same-name fn that a trait impl method calls through `Self::`, its type or `self.`,
  and the file has no inherent fn of that name. See [Recursion](#recursion).
* The body mentions the function and has an opaque source or an unresolved mapper, or the body has
  an opaque source and some fn of the file calls the function. These relaxations are
  [pending](#pending-phases-b-and-c).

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
example.rs:8:1: DOC002 errors-doc: [`Error::Sql`] is what `run` maps `fetch_one`'s errors into; replace the bullet with "* [`fetch_one`]'s errors, as [`Error::Sql`]." under `Forwarded from calls`
example.rs:12:1: DOC002 errors-doc: [`Error::Closed`] documents an error rather than a forwarded call; move it to `Returned directly`
```

## Diagnostics

Every diagnostic has the code `errors-doc`. Each one is reported once per error or callee, at its
first site:

* Missing errors point at the site: the `?`, the `Err`, the `ok_or` method, or the callee's name.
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
| `` `f` returns [`X`] directly, wrapped in [`E::V`], but `Returned directly` has no bullet for it; add "* [`X`], as [`E::V`], if ..." `` | The body wraps `X` in `E::V`. | Add the converted bullet, or one for `E::V`. |
| `` `f` forwards errors from `g`, but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors." `` | The body forwards `g`'s errors, and no bullet names `g`. | Add the bullet, with `g`'s full path. |
| `` `f` maps errors from `g` into [`E::V`], but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [`E::V`]." `` | The body maps `g`'s error into `E::V`, such as with `.map_err(..)`. | Add the bullet with its `as` clause. |
| `` `f` converts errors from `g` into [`E`], but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [`E`]." `` | The body converts `g`'s error explicitly. | Add the bullet with its `as` clause. |
| `` `f` wraps errors from `g` in an [`anyhow::Error`], but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [`anyhow::Error`]." `` | `.context(..)` on `g`'s error outside an `anyhow` fn. | Add the bullet with its `as` clause. |
| `` `f` maps errors from `g` with `m`, which `errors-doc` can't resolve, but `Forwarded from calls` has no bullet for it; add "* [`g`]'s errors, as [..].", naming what the errors become in place of `[..]` `` | The mapper `m` can't be resolved. | Add the bullet, with an `as` clause that links what `m` builds. |
| `` `f` forwards errors from `g`, whose closures return [`E::V`], but `# Errors` documents neither; add "* [`g`]'s errors." under `Forwarded from calls` or "* [`E::V`] if ..." under `Returned directly` `` | A closure passed to `g` builds `E::V`, and `g` returns the closure's result. | Add either bullet. |
| `` `f` returns the [`E`] that `h` builds, but `Returned directly` has no bullet for it; add a bullet for the variant `h` builds, or "* [`E`] if ..." `` | `Err(h(..))` returns an error that the helper `h` builds, and the scan can't resolve which. `E` is `h`'s return type. | Add a bullet for the error `h` builds. |
| `` `f` returns an error that `h` builds, but `Returned directly` has no bullet for it; add a bullet for the variant `h` builds `` | The same, when `h`'s return type isn't known, such as for a helper in another file. | Add a bullet for the error `h` builds. |
| `` `f` can fail, but its `# Errors` section has no subsection; document its errors under `## Returned directly` and `## Forwarded from calls` `` | A section of prose only, in a fn whose body has an error source. | Add the subsections. |
| `` `f` can fail, but its `# Errors` section has no subsection; document the errors of the values it forwards under `## Forwarded from values` `` | The same, in a fn whose only error sources are [opaque](#spawned-tasks-and-other-opaque-sources). | Add the subsection. |

### `as` clauses

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` `f` maps errors from `g` into [`E::V`], but its bullet has no `as` clause; write "* [`g`]'s errors, as [`E::V`]." `` | The call's errors are mapped explicitly, and its bullet has no `as`. | Add the `as` clause. |
| `` `f` maps errors from `g` into [`E::V`], but its bullet says ", as [`E::W`]"; write "* [`g`]'s errors, as [`E::V`]." `` | The `as` targets don't match what the mapping builds. | Name the mapping's targets. |
| `` `f` forwards errors from `g` without mapping them explicitly, but its bullet says ", as [`E`]"; write "* [`g`]'s errors." `` | The call's error leaves through `?` or unchanged, which takes no `as`. | Remove the `as` clause. |
| `` `f` returns [`X::V`] directly, converted into [`E`], but its bullet has no `as` clause; write "* [`X::V`], as [`E`], if ..." `` | An explicitly converted error without `as`. | Add the `as` clause. |
| `` `f` returns [`E::A`] directly without converting it, but its bullet says ", as [`E`]"; write "* [`E::A`] if ..." `` | An `as` clause on an error that isn't converted. | Remove the `as` clause. |
| `` `f` returns [`E::A`] directly, converted from [`X::V`] by a `From` conversion of this file, which needs no `as`, but its bullet says ", as [`E::A`]"; write "* [`E::A`] if ..." `` | An `as` clause on an error that a same-file `From` respells. | Name the converted variant without `as`. |

A mapper that may build several errors needs all of them as targets, and a bullet whose `as` clause
fits another mapping of the same call documents that one, and leaves this one missing:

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
example.rs:14:1: DOC002 errors-doc: `insert_row` maps errors from `insert` into [`Error::Timeout`] or [`Error::PayloadRejected`], but its bullet says ", as [`Error::PayloadRejected`]"; write "* [`insert`]'s errors, as [`Error::Timeout`] or [`Error::PayloadRejected`]."
```

### Stale documentation and wrong placement

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` [`E::V`] is documented under `Returned directly`, but `f` never returns it directly; remove the bullet, or document the call that returns it under `Forwarded from calls` `` | See [Stale `Returned directly` bullets](#stale-returned-directly-bullets). | Document the call that returns it, or remove the bullet. |
| `` "[`g`]'s errors" names a function whose errors `f` never forwards `` | See [Stale `Forwarded from calls` bullets](#stale-forwarded-from-calls-bullets). The body never calls `g`, or calls it without forwarding its error. | Name the function that is forwarded, or remove the bullet. |
| `` "[`g`]'s errors" repeats an earlier bullet with the same `as` clause; remove it `` | Two bullets for the same call and mapping. | Remove one. |
| `` "[`g`]'s errors" documents a forwarded call; move it to `Forwarded from calls` `` | See [Wrong placement](#wrong-placement). | Move the bullet. |
| `` [`E::V`] documents an error rather than a forwarded call; move it to `Returned directly` `` | See [Wrong placement](#wrong-placement). | Move the bullet. |
| `` [`E::V`] is what `f` maps `g`'s errors into; replace the bullet with "* [`g`]'s errors, as [`E::V`]." under `Forwarded from calls` `` | See [Wrong placement](#wrong-placement). | Replace the bullet. |
| `` [`g`] names a function whose errors `f` forwards rather than an error; replace the bullet with "* [`g`]'s errors." under `Forwarded from calls` `` | See [Wrong placement](#wrong-placement). | Replace the bullet. |
| `` [`E::V`] is what `f` maps `g`'s errors into, which "* [`g`]'s errors, as [`E::V`]." documents under `Forwarded from calls`; remove the bullet `` | A head for a mapped error beside the call's bullet. See [Stale `Returned directly` bullets](#stale-returned-directly-bullets). | Remove the bullet. |
| `` [`g`] names a function rather than an error, and `Forwarded from calls` documents the errors that `f` forwards from it; remove the bullet `` | A head that names a forwarded function beside the call's bullet. | Remove the bullet. |
| `` "[`g`]'s errors, as [`E::V`]" documents nothing: `f` forwards errors from `g` without mapping them explicitly; remove the bullet `` | See [Bullets that document nothing](#bullets-that-document-nothing). The message describes each way the body maps `g`'s errors. | Remove the bullet. |
| `` "[`E::A`], as [`X`]" documents nothing: `f` returns [`E::A`] directly without converting it; remove the bullet `` | The same for a direct bullet. | Remove the bullet. |
| `` "`attempt`'s errors" names a closure, which is never a callee; document the calls whose errors `attempt` returns, which `f` forwards `` | A call bullet that names a closure the body binds with `let`, linked or in a code span. | Document the closure's calls. |

### Format findings

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` this `# Errors` section uses the old format; replace "Returns an error if:" with a `## Returned directly` subsection (...) and a `## Forwarded from calls` subsection (...) `` | See [Migrating from the old format](#migrating-from-the-old-format). | Migrate the section. |
| `` this `# Errors` section uses the old format; document its errors in a `## Returned directly` subsection (...) and a `## Forwarded from calls` subsection (...) `` | The same, without the exact intro "Returns an error if:". | Migrate the section. |
| `` remove "Returns an error if:": the subsection headings replace it `` | The old intro before the subsections. | Remove it. |
| `` this bullet is outside the subsections and documents nothing; move it to `## Returned directly` or `## Forwarded from calls` `` | A bullet before the first subsection. | Move it. |
| `` `Returned Directly:` isn't an `# Errors` subsection; write the heading as `## Returned directly` `` | A title that differs from a known one in case or by a trailing `:`. | Fix the heading. |
| `` `Notes` isn't an `# Errors` subsection, and its content documents nothing; use `## Returned directly`, `## Forwarded from calls` or `## Forwarded from values` `` | Another subsection title. | Use a known subsection. |
| `` write `### Returned directly` one level below the `Errors` header, as `## Returned directly` `` | A subsection header at another level. | Fix the level. |
| `` the subsections go in the order `## Returned directly`, `## Forwarded from calls`, `## Forwarded from values`; move `## Returned directly` up `` | Subsections out of order. | Reorder them. |
| `` the section has a second `## Forwarded from calls` subsection; merge them `` | Two subsections of a kind. | Merge them. |
| `` `## Returned directly` documents nothing; add its bullets or remove the subsection `` | An empty subsection. | Remove it. |
| `` start the bullet with a link to the error it documents, such as "* [`Error::NotFound`] if ..." `` | A `Returned directly` bullet without a linked head. | Link the error. |
| `` a bullet documents one error; write a bullet for each of [`E::A`] and [`E::B`] `` | Several heads in one bullet. | Split the bullet. |
| `` write the converted error as "* [`X::V`], as [`E`], if ..." `` | An old converted head: `converted from`, `wrapping`, `(wrapped in ..)` or `(as ..)`. | Use the `as` clause. |
| `` write "* [`g`]'s errors." under `## Forwarded from calls` `` | A bullet in the old `Forwards ..` wording. A parameter keeps its code span, as "* `tx`'s errors.". | Use the new wording. |
| `` name the function whose errors are forwarded, as "* [`path::to::func`]'s errors." under `## Forwarded from calls` `` | An old `Forwards ..` bullet without a possessive link. | Name the function. |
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
/// Returns an error if:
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
example.rs:5:1: DOC002 errors-doc: remove "Returns an error if:": the subsection headings replace it
example.rs:9:1: DOC002 errors-doc: write "* [`validate`]'s errors." under `## Forwarded from calls`
example.rs:10:1: DOC002 errors-doc: write "* [`normalize`]'s errors.", followed by ", as [`E::V`]" if the errors are mapped explicitly
example.rs:11:1: DOC002 errors-doc: name each `as` target with an intra-doc link, such as ", as [`Error::Sql`]"
example.rs:12:1: DOC002 errors-doc: [`sqlx::Error`] documents an error rather than a forwarded call; move it to `Returned directly`
example.rs:13:1: DOC002 errors-doc: "[`tokio::task::JoinHandle`]'s errors" names a type, not a function; name the function whose errors are forwarded, or write "* [`tokio::task::JoinHandle`] if ..." under `## Returned directly` for an error the fn returns
example.rs:15:1: DOC002 errors-doc: the subsections go in the order `## Returned directly`, `## Forwarded from calls`, `## Forwarded from values`; move `## Returned directly` up
example.rs:15:1: DOC002 errors-doc: write `### Returned directly` one level below the `Errors` header, as `## Returned directly`
example.rs:17:1: DOC002 errors-doc: a bullet documents one error; write a bullet for each of [`Error::Empty`] and [`Error::Invalid`]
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

### Contract findings

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` a trait method declaration's `# Errors` section is either only a `## Returned directly` subsection or exactly "Implementations document their errors." `` | A declaration's section with other prose, or empty. | Use one of the two forms. |
| `` ... is either only a `## Returned directly` subsection or exactly "Implementations document their errors.", not both; remove one `` | The sentence and a subsection. | Keep one. |
| `` ... is either only a `## Returned directly` subsection or exactly "Implementations document their errors."; remove the prose before the subsections `` | Other prose before a declaration's subsections. | Remove the prose. |
| `` a trait method declaration's contract has only a `## Returned directly` subsection; remove `## Forwarded from calls` `` | Another subsection in a declaration. | Remove it. |
| `` a trait method declaration's contract lists errors, not forwarded calls; replace "[`g`]'s errors" with the errors it returns `` | A forwarded call under a declaration's `Returned directly`. | List the errors. |
| `` a trait method declaration's contract lists errors, not forwarded calls; replace this bullet with the errors the method returns `` | An old `Forwards [`g`]'s ..` bullet in a declaration. | List the errors. |
| `` this `# Errors` section uses the old format; a trait method declaration's `# Errors` section is either only a `## Returned directly` subsection or exactly "Implementations document their errors." `` | A declaration's section in the old format. | Use one of the two forms. |

### Other diagnostics

* `parse-error: syn failed to parse the file (...); errors-doc is skipped`: the rule can't check a
  file that `syn` can't parse. `comment-greedy-wrap` still checks it. When other rules that need
  the syntax tree are enabled too, the one diagnostic names them all, such as `errors-doc,
  symbol-order are skipped`.
* `` parse-error: can't tell whether this file is a `#[cfg(test)]` module: ... ``: the rule skips
  test code, and the parent file can't be read or parsed. See [Which fns are
  checked](#which-fns-are-checked).

## Migrating from the old format

A section in the old format, a `Returns an error if:` list, gets one finding at its first line, and
no other finding until it is migrated:

```rust
/// Loads the config.
///
/// # Errors
///
/// Returns an error if:
///
/// * [`Error::NotFound`] if `path` is empty.
/// * Forwards [`read_file`]'s return values on failure.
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
example.rs:5:1: DOC002 errors-doc: this `# Errors` section uses the old format; replace "Returns an error if:" with a `## Returned directly` subsection ("* [`E::V`] if ..." for each error the fn builds) and a `## Forwarded from calls` subsection ("* [`f`]'s errors." for each forwarded call, with ", as [`E::V`]" when it is mapped explicitly)
```

Migrate it in two steps. First, mechanically, by bullet kind:

| Old | New |
| --- | --- |
| `Returns an error if:` | Removed: the subsection headings replace it. |
| ``* [`E::V`] if ..``, also with condition sub-bullets or `when`/`for`/`unless` conditions | The same bullet under `## Returned directly`. |
| ``* [`A`], [`B`] or [`C`] if ..`` | One bullet per variant. |
| ``* Forwards [`f`]'s return values on failure.`` | ``* [`f`]'s errors.`` under `## Forwarded from calls`. |
| ``* Forwards [`f`]'s return values as [`E::V`] on failure.`` | ``* [`f`]'s errors, as [`E::V`].`` |
| ``* Forwards [`f`]'s return values on failure, except [`E::X`].`` | ``* [`f`]'s errors, except [`E::X`], which it handles.`` |
| ``* Forwards [`a`] and [`b`]'s return values ..``, or `Forwards the return values of:` with sub-bullets | One bullet per function. |
| ``* Forwards `tx`'s return values on failure.`` | ``* `tx`'s errors.`` |
| ``* [`Error`] converted from [`X::V`] if ..``, ``* [`E::P`] wrapping [`X::V`] if ..`` | ``* [`X::V`], as [`Error`], if ..``, ``* [`X::V`], as [`E::P`], if ..`` |
| ``* [`anyhow::Error`] if ..`` for `bail!`/`ensure!` | The same bullet under `## Returned directly`. |
| `# Errors:` | `# Errors`. |
| A trait declaration's ``Implementations must document their error conditions.`` or ``Returns an [`X`] on failure.`` | ``Implementations document their errors.``, or a `## Returned directly` subsection with an ``[`X`] if ..`` bullet. |
| The prose-only ``This method does not currently return an error.`` of an infallible fn | Unchanged. |

Then the new findings show what needs the body:

* A variant bullet that documents a mapped call, such as ``[`Error::Sql`] if the query fails.`` for
  `.map_err(Error::Sql)`, becomes ``* [`f`]'s errors, as [`Error::Sql`].`` under
  `Forwarded from calls`.
* A link in a condition that documented a forwarded call no longer documents it: add a bullet for
  the call.
* An explicit mapping, such as `.map_err(Into::into)`, `X::from` or a `.context(..)` outside an
  `anyhow` fn, needs an `as` clause; an implicit `?` needs none.
* An unresolved mapper needs ``, as [`E::V`]`` with what it builds.
* Bullets that cover both `bail!` conditions and `.context(..)` calls are split: the conditions
  under `Returned directly`, the calls under `Forwarded from calls`.
* The errors of values the rule can't attribute go under `## Forwarded from values`.

## Pending: phases B and C

These parts of [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23) aren't
implemented yet, so the rule keeps its earlier behavior for them:

* **Phase B:** the presence rule of `Forwarded from values`, which will require the subsection when
  the fn has a confirmed opaque site at its own depth and report it otherwise; and the removal of
  the relaxations of the reverse checks beside opaque sites and unresolved mappers: an unresolved
  mapper keeps every `Returned directly` bullet, an opaque source keeps type heads, and a mentioned
  or file-called function's bullet is kept.
* **Phase C:** closures passed to a call, whose errors will be documented in the fn's subsections
  beside a bullet for the call, rather than either-or; spawned tasks, whose join error and task
  error will be attributed for a traceable handle; and the signature, body and call-site
  constraints of pass-through helpers.

## Known limits and when to suppress

The rule reads syntax, not types. These cases are known to be wrong or incomplete:

* Errors that flow through a variable, other than a binding of a call or of an error that a
  constructor or a resolved helper builds, are opaque. The rule requires no bullet for them, and
  [`errors-doc-opaque`](errors-doc-opaque.md) reports their sites for confirmation. Examples:
  * A variable reassigned after its `let`.
  * An `Err(..)` bound with `let` and returned later, such as `let r = Err(Error::A); r`.
  * A binding of a `select!` arm, such as the `result` of `result = self.scan() => result?`.
  * A binding of an `if` or a `match` whose branches are different calls, such as
    `let r = if c { a() } else { b() }; r`.
  * A method of an error received as a value, such as `Err(error.in_archive(..))` after
    `if let Some(error) = run.error.take()`.
* A `break Err(..)` value of a loop is neither checked nor an opaque site.
* An adaptor applied to an awaited async block, as in `async { load().await }.await.map_err(..)`,
  is read as building its mapped errors directly, so the fn is told to add
  ``* [`Error::Io`] if ..`` under `Returned directly` instead of
  ``* [`load`]'s errors, as [`Error::Io`].``. Map the call inside the block instead. In the same
  way, `.collect::<Result<..>>().map_err(..)` maps the errors of `collect`, not of the calls whose
  items it collects.
* A closure passed to a call, such as the `|| read(p).map_err(Error::Io)` of
  `retry(|| read(p).map_err(Error::Io))?`, makes the call's bullet accept either no `as` clause or
  one naming the closure's errors, until [phase C](#pending-phases-b-and-c) checks such closures.
  An adaptor of a closure value that converts or adds a context, such as
  `retry(|| read(p).context(..))?`, maps the call as it maps `read`.
* A section in the old format gets only its migration finding, so a statement-level
  `allow(errors-doc)` in the fn covers nothing and is reported as an unused suppression until the
  section is migrated.
* A binding of a sink call without a type annotation, such as
  `let ids = items.map(parse).collect::<Result<Vec<_>, _>>(); ids?`, forwards the sink, `collect`,
  instead of `parse`. Apply `?` to the sink itself, which forwards `parse`.
* Helpers and mappers in another file, or more than one level deep, can't be resolved.
* A `From` conversion in another file isn't seen, so an implicit `?` takes no `as`, and an explicit
  conversion is checked only against the fn's error type or `X`, not against the variant it builds.
* The `anyhow` result type is recognized only as [`anyhow` fns](#anyhow-fns) describes.
* Different functions with the same last segment, such as two `send` methods, satisfy each other's
  unqualified bullets.
* Query builder types are known only for the `sqlx` fns listed above.
* A callable argument named by an unqualified path that the file doesn't declare, such as
  `execute(cfg, imported_fn)`, isn't a spelling of the call. Forward `execute`.
* Return types are recognized by name only. An alias that doesn't end with `Result` isn't checked.
* A call of a closure bound with `let` forwards only the callee of the closure's value. The `?`
  sites, `return Err(..)`s and anyhow macros of its body aren't required, and a call whose result
  the fn handles adds nothing: only calls in a return position do. So after
  `let attempt = |x| { load(x)?; store(x) };`, `if attempt(1).is_err() { .. }` requires nothing,
  and `attempt(2)?` requires `store` only.
  [y-scope/yscope-linter#22](https://github.com/y-scope/yscope-linter/issues/22) tracks checking the
  body at those calls, as for in-place closures.
* A closure that runs in place keeps its `?` sites and `return`s to itself, and their errors aren't
  required, when its call isn't itself in a return position. Examples:
  * Its result is bound with `let` and returned later: `let result = (|| ..)(); result?`.
  * Its call is under `.context(..)`, `.with_context(..)` or `.map_err(..)`, as in
    `(|| ..)().context(..)?`. Only the call in the closure's value is required.
* Any fn whose last segment is `scope` or `block_in_place` and whose only argument is a closure is
  treated as running it in place.
* Name bindings are flat per fn: a `let` inside a closure or a nested block replaces an outer
  binding of the same name for the rest of the fn. So in
  `let result = load(); std::thread::scope(|_| { result?; let result = store(); result })` at the
  fn's tail, `result?` is taken as a forward of `store`, and `load` isn't required. The other way
  around, after `let r = load(); { let r = self.res; .. }`, a later `r?` is an opaque site instead
  of a forward of `load`. Rename the inner binding. A pattern binding, such as the `r` of
  `for r in rx` or of a `match` arm, hides an outer binding of the same name only inside the loop or
  the arm.
* When the rule skips test code, out-of-line `#[cfg(test)]` modules declared with `#[path]`, or
  inside an inline module of the parent, are checked as non-test code.
* A trait impl method's same-name call through `Self::`, its type or `self.` is matched to an
  inherent fn of the file by the last segment of the impl's type only, and receiver kinds are
  ignored. Inherent impls in `#[cfg(test)]` code count too. So an inherent `submit` of an unrelated
  `Client` in a nested module, or a test-only inherent `submit`, makes the call of a non-test trait
  impl a forward, and the call of a `Box<Client>` impl is an optional forward although it is
  recursion.
* A function that takes a fallible closure, and whose result the fn returns, is assumed to pass the
  closure's errors on unchanged. When the function wraps, replaces or swallows them, suppress the
  findings of that call with a statement-level `allow(errors-doc)` whose reason says what the
  function does, and document the errors that really leave the fn.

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
