# `errors-doc-opaque`

Code: `DOC005`, in the `DOC` set. See the [rule index](README.md) for the codes of all rules.

[`errors-doc`](errors-doc.md) checks an error site only when it can name the error's source: a call,
a variable bound to a call, or an error built in place. Every other site is an opaque site, such as
`res?` on a variable, `handle.await?` on a task or `Err(e)` of a value. `errors-doc` asks for no
bullet for an opaque site, so this rule reports each one, and a reviewer confirms that its errors
are documented: each opaque site of a documented fn, at every depth of its body, is a finding until
a suppression that covers its statement confirms it, with a reason.

```rust
/// Streams the messages.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::open`]'s errors.
fn messages(store: &Store) -> Result<impl Iterator<Item = Result<String, Error>>, Error> {
    let cursor = store.open()?;
    let pending = store.pending;
    pending?;
    Ok(cursor.map(|res| {
        let doc = res?;
        Ok(doc.message)
    }))
}
```

```console
$ yscope-linter example.rs
example.rs:11:12: DOC005 errors-doc-opaque: `pending?` forwards `pending`, bound from `store.pending`, which `errors-doc` can't attribute; confirm that `# Errors` documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)`
example.rs:13:22: DOC005 errors-doc-opaque: `res?` forwards an item of `cursor`, bound from `store.open()`, in a closure, which `errors-doc` can't attribute; confirm that its errors are documented where they go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)`
```

The `pending?` site sends its error to the fn's caller, so the reviewer checks that `# Errors`
documents it, here under `## Forwarded from values`, and confirms the site. The `res?` site sends
its error to an item of the returned iterator, so its confirmation says where that error goes:

```rust
/// Streams the messages.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Store::open`]'s errors.
///
/// ## Forwarded from values
///
/// * The store's pending error, as [`Error::Pending`].
fn messages(store: &Store) -> Result<impl Iterator<Item = Result<String, Error>>, Error> {
    let cursor = store.open()?;
    let pending = store.pending;
    pending?; // yscope-linter: allow(errors-doc-opaque): becomes `Error::Pending` through `From`
    Ok(cursor.map(|res| {
        // yscope-linter: allow(errors-doc-opaque): becomes `Error::Mongo` through `#[from]`
        let doc = res?;
        Ok(doc.message)
    }))
}
```

## Contents

* [Which fns are checked](#which-fns-are-checked)
* [Which sites are reported](#which-sites-are-reported)
* [Confirming a site](#confirming-a-site)
* [Diagnostics](#diagnostics)
* [Migrating](#migrating)
* [Known limits and when to suppress](#known-limits-and-when-to-suppress)

## Which fns are checked

The rule checks the fns that `errors-doc` checks with a body: fns, methods and trait default
methods that return a `Result`, or an `impl Future` whose output is one, and whose docstring has an
`# Errors` section. See [Which fns are checked](errors-doc.md#which-fns-are-checked).

These are not checked:

* A fn without an `# Errors` section. Its opaque sites aren't reported, since there is nothing to
  confirm them against.
* A trait method without a default body, and a fn that returns an `impl Future` without ending with
  an `async` block, which have no body for the rule to scan.
* Test code, if the rule skips it: with `--skip-tests` or a list that names the rule, such as
  `--skip-tests=DOC005`, or with `skip-tests = true` or such a list in the [`Cargo.toml`
  settings](../../README.md#settings). `--skip-tests=errors-doc` doesn't skip this rule.

The rule needs the file's syntax tree. A file that `syn` can't parse gets one `parse-error`
diagnostic that names every skipped rule, and the rule skips the file.

## Which sites are reported

A site is reported at its `?`, or at the start of the expression whose value is returned, as
`errors-doc` reports its obligations. These are opaque sites:

| Site | Example |
| ---- | ------- |
| `?` on a variable, a parameter, a field, an index or a dereference | `res?`, `self.pending?` |
| A returned variable, field, index or dereference | `result` at the fn's tail |
| An awaited task, with its join error | `handle.await?`, `tokio::spawn(..).await?` |
| The outer `?` of `x??`, except for `timeout(..)` | `handle.await??` |
| A returned `x?`, whose value is the `Result` inside `x`, except for `timeout(..)` and `Err(..)?` | `handle.await.map_err(Error::Join)?` at the fn's tail |
| A call whose callee can't be named | `(self.callback)(..)?` |
| A `try_join!` future that isn't a call, a macro or an async block | `fut` in `tokio::try_join!(fut, load())?` |
| `?` on a `select!` or a `try_join!` whose arguments the rule can't parse | `tokio::select! { .. }?` |
| A `?` in a macro whose arguments the rule can't parse | `sqlx::query!(.. load()?)` |
| `Err(..)` of a value, or of a converted value | `Err(e)`, `Err(e.into())` |
| An adaptor on a value that the rule can't resolve | `x.map_err(to_status)?`, `value.context("..")?`, `x.ok_or(e)?` |
| A sink whose items the rule can't trace | `items.collect::<Result<Vec<_>, _>>()?` |
| A value method that may return the receiver | `cached.clone()?`, `x.unwrap_or(y)?` |

Sites are reported at every depth of the fn's body:

* The body itself, the closures it runs in place, and the async blocks it awaits directly, such as
  `async { .. }.await?`, the future of `timeout(d, async { .. }).await??`, or an async block that
  `try_join!` awaits. Their errors leave the fn. So do the in-place scopes bound with `let`, such
  as `let r = async { .. }.await;` or `let r = (|| { .. })();`, when a later `r?`, `return r` or
  tail `r` passes the value on, under error adaptors such as `.context(..)` but not `.map_err(..)`.
  The binding itself is then no site. A value that leaves only through `r.map_err(f)` has its
  errors mapped, so the scope stays nested, as in `async { .. }.await.map_err(f)?`.
* Closures, including the ones passed to iterator and stream adaptors and to `tokio::spawn`, async
  blocks, `try` blocks and the bodies of `stream!` and `try_stream!`. Their errors leave the closure
  or the block, and go wherever the closure's value goes.

The arm bodies of a `select!` run at the fn's own depth. A closure that runs in place is scanned
once, as part of the fn.

Inside a nested scope, a returned value is reported only if it is shaped like an error: `Err(..)`,
`.ok_or(..)`, `.ok_or_else(..)`, `.map_err(..)`, `.context(..)` or an awaited task. So
`.map(|item| item.name)` reports nothing, since the closure's value need not be a `Result`. A `?` in
a nested scope that returns an `Option` is no error site, so these report nothing:

* A closure whose return type is an `Option`, or whose value or a `return` value is `Some(..)` or
  `None`, such as `.and_then(|x| { let p = x.parent?; Some(p) })`.
* The closure of `.filter_map(..)`, `.find_map(..)`, `.map_while(..)` and `.scan(..)`.
* An async or `try` block whose value or a `return` value is `Some(..)` or `None`.

A site whose source `errors-doc` names is never reported, even inside a closure:

* `?` on a call or a macro, or on a variable bound to one: `load()?`, `write!(f, "..")?`,
  `let r = load(); r?`, also through `.clone()`, a type annotation or an alias: `r.clone()?`,
  `let r: Result<..> = load(); r?`, `let s = r; s?`. A returned call or macro is none either, such
  as a tail `writeln!(f, "..")`. A type annotation or an alias of a sink call, such as
  `let v: Result<Vec<_>, _> = items.collect(); v`, isn't a binding of the call, so `v` is a site.
* A variable bound to a `match` that passes a call's `Result` on and diverges otherwise:
  `let r = match load() { Err(e @ Error::A) => return Err(e), r => r }; r?`.
* A method of `self` that the file defines, even when its name is a value method's, such as a
  parser's own `self.expect(b':')?`, and an awaited `.collect()`, such as `body.collect().await?`.
* A call under an adaptor: `res.map_err(Error::Mongo)?`, which returns `Error::Mongo` directly, and
  `send().map_err(to_status)?`, a forward of `send` under a mapper.
* `Err(..)` of an error built in place, of a binding of one, or of a helper the rule can't resolve:
  `Err(Error::Closed)`, `Err(errors::transport("x"))`. The helper may be a method of a variable
  bound to a call, of a parameter or of a field of `self`, also in `.ok_or(..)` and
  `.ok_or_else(|| ..)`: `Err(reader.corrupt(..))`, `x.ok_or_else(|| reader.corrupt(..))?`.
* A call of a `let` closure whose value is an error built in place:
  `let internal = |reason| Err(Error::Internal { reason }); return internal("..");`.
* A literal or a message built in place: `Err(())`, `Err(false)`, `x.ok_or(())?`,
  `Err(format!(..))`, `Err("closed".to_owned())`.
* The forwarding arms of a `match` or an `if let` on a call, or on a variable bound to one, also
  through `&`: a catch-all `r => r?`, or `r => r` in a return position while no earlier arm such
  as `Err(_)` takes every error, such as
  `match fs::remove_file(p) { Err(e) if e.kind() == NotFound => Ok(()), r => r }`, and
  `Err(e) => return Err(e)`, also with `e @ Pat`, a guard, a conversion, `.clone()` or `?`, or under
  an anyhow context such as `Err(e.context(..))` or `Err(e).with_context(..)`. Any other method of
  the error, such as `Err(e.in_archive(..))`, maps the call's error.
* The error parameter of the closure of `.or_else(..)`, and of the first closure of
  `.map_or_else(..)`, on a call or on a variable bound to one, which binds the call's error like an
  `Err(e)` arm:
  `fs::remove_file(p).or_else(|e| if e.kind() == NotFound { Ok(()) } else { Err(e) })`. So does
  `Err` itself in that place: `load().or_else(Err)`, `load().map_or_else(Err, ..)`. A `let` in the
  closure's body that binds the parameter's name again binds it to its initializer instead, so
  `|e| { let e = Error::A; Err(e) }` returns `Error::A` directly, and `|e| { let e = x; Err(e) }`
  makes `Err(e)` a site.
* `Ok` and `Some` passed as a callable, which build no error: `o.map_or_else(|| Err(..), Ok)`,
  `load().and_then(Ok)`.
* The `Err(e)` binding of a `let`-`else` on a call, and a variable bound to the error arm of a
  `match` on a call that diverges otherwise: `let Err(e) = load() else { return Ok(()) }; Err(e)`,
  `let e = match load() { Ok(v) => return Ok(v), Err(e) => e }; Err(e)`.
* An awaited callable parameter: `fut.await?` with `fut: impl Future<Output = Result<..>>`.

The message names the site and, where the rule can trace it, where its value comes from:

* A `let` binding: "`` `pending`, bound from `store.pending` ``".
* A closure parameter of an iterator or stream method: "an item of `cursor`, bound from
  `store.open()`".
* A `for` loop: "an item of `rx`".
* A `match` or `if let` pattern: "a value bound by a pattern of `x`", or of the origin of `x` if it
  has one.
* The `let` binding of an in-place scope: "`` `r?` forwards `r`, bound from an awaited async block,
  whose value is the parameter `x` ``".
* The error parameter of `.or_else(|e| ..)` or `.map_or_else(|e| .., ..)`, and an `Err` in its
  place: "the error of the parameter `x`".
* A field or a parameter: "the field `self.pending`", "the parameter `res`".
* A task: "the join error of `h`, bound from `tokio::spawn(..)`".

Where it can't trace the value, such as a variable assigned again after its `let`, the message
says "an error whose source can't be traced".

## Confirming a site

A site is confirmed by an `allow` that names `errors-doc-opaque` or `DOC005`, gives a reason, and
covers one statement:

* An own-line `allow` above the statement, which covers the whole statement, as for any rule. See
  [`allow`: a line, a comment block or a
  fn](../suppression.md#allow-a-line-a-comment-block-or-a-fn).
* A trailing `allow`, which covers only its own line, so it must be on the line of the site: the
  line of its `?`, or of the start of the returned expression. Only the own-line form covers every
  line of a statement that spans several.

One `allow` covers every site of its statement, such as both sites of `res??`, or every site in a
closure that the statement passes on:

```text
// yscope-linter: allow(errors-doc-opaque): the items carry the cursor's errors as `Error::Mongo`
Ok(cursor.map(|res| {
    let doc = res?;
    Ok(doc.message)
}))
```

Every broader form is an `invalid-suppression` for this rule, and confirms nothing:

* An `allow` in a fn's header, from its first attribute or doc line through its `fn` line, which
  covers every `errors-doc` finding of the fn. A trailing `allow` on the line of a one-line fn is in
  its header too.
* `allow-item`, `allow-start`, `allow-end` and `allow-file`.
* A set prefix, such as `allow(DOC)`. The rule's own name or code must be given.

Each rejection is an `invalid-suppression` that names the form and says where to put the
confirmation instead. For a set prefix in a body-level `allow`, it asks for the rule's name or code.
For a set prefix in any other form, or in an `allow` in a fn's header, where naming the rule would
be rejected too, it asks for the set's other rules instead, such as
`allow-file(DOC001, DOC002, DOC003, DOC004, DOC006)`, and for a statement-level `allow` at each
site. [Rules confirmed one statement at a time](../suppression.md#rules-confirmed-one-statement-at-a-time)
shows each form with its message.

A rejected form still suppresses the other rules it names. `allow(DOC)` still covers the findings of
`comment-greedy-wrap`, `errors-doc`, `trait-params-doc`, `tuple-returns-doc` and `type-params-doc`,
and is reported as unused if it covers none. These rejections are reported only where the rule
runs. A `--rule ORG` run doesn't fail on them, and neither does test code that the rule skips with
`--skip-tests` or a `skip-tests` list that names the rule: a `#[test]` fn, a `#[cfg(test)]` item
with the `allow` and `allow-item` comments directly above it, or an out-of-line test module. An
`allow-file`, `allow-start` or `allow-end` above a test item is still reported.

A confirmation is independent of `errors-doc`:

* An `allow(errors-doc-opaque)` doesn't silence an `errors-doc` finding on the same statement.
* An `allow(errors-doc)` doesn't confirm an opaque site.

When a confirmed site is removed, or rewritten so that its source can be named, such as
`res.map_err(Error::Mongo)?`, its `allow` covers nothing and is an `unused-suppression`.

## Diagnostics

Every diagnostic has the code `errors-doc-opaque`.

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` <site>, which `errors-doc` can't attribute; confirm that `# Errors` documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)` `` | An opaque site at the fn's own depth, whose errors leave the fn. | Check that `# Errors` documents its errors and confirm it, or name its source. |
| `` <site>, in <scope>, which `errors-doc` can't attribute; confirm that its errors are documented where they go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)` `` | An opaque site in a nested scope. `<scope>` is "a closure", "an async block", "a `try` block" or "a `stream!` or `try_stream!` body". | Confirm it, or name its source. |

`<site>` describes the site and its origin, such as "`` `res?` forwards an item of `cursor`, bound
from `store.open()` ``".

With `--diff` or `FILE:RANGES`, a diagnostic is kept when any line of its fn is selected, from its
first attribute or doc line to its closing brace.

## Migrating

The rule is new and runs by default. To migrate a workspace:

1. Run the linter, and for each opaque site, decide where its errors go.
2. Where the source can be named, rewrite the site so that `errors-doc` checks it, such as
   `store.next().map_err(Error::Mongo)?`, and document it under `## Forwarded from calls`.
3. Otherwise check that the errors are documented where they go, in `# Errors` for a site at the
   fn's own depth, and confirm the site with `// yscope-linter: allow(errors-doc-opaque): <reason>`
   above its statement, or at the end of the line of the site.
4. Replace a set prefix that the rule rejects. In a body-level `allow(DOC)` that should confirm a
   site, add `DOC005`. In `allow-item(DOC)`, `allow-start(DOC)`, `allow-end(DOC)`, `allow-file(DOC)`
   and a fn-header `allow(DOC)`, name the set's other rules, such as
   `allow-file(DOC001, DOC002, DOC003, DOC004, DOC006)`.

A confirmed site's errors are documented under `## Forwarded from values`, whose content
`errors-doc` doesn't read; see [`Forwarded from values`](errors-doc.md#forwarded-from-values).
`errors-doc` still relaxes its stale checks beside opaque sites, as [Spawned tasks and other opaque
sources](errors-doc.md#spawned-tasks-and-other-opaque-sources) describes. Requiring the subsection
when a fn has a confirmed site at its own depth, and removing those relaxations, come with phase B
of [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23).

## Known limits and when to suppress

* Statements inside macro bodies, such as `select!` and `stream!`, aren't statement units for
  suppressions. Inside a macro body, an own-line `allow` covers only the next line, so it confirms a
  site whose `?` is on that line, and a trailing `allow` confirms the sites on its own line. An
  `allow` above the whole macro statement covers every site in it.
* A `select!` arm's binding isn't a binding of the arm's future, so `result = self.scan() =>
  result?` is an opaque site. The same holds for the outputs of `tokio::join!(..)`, such as
  `let (a, b) = tokio::join!(upload(..), index(..)); a?`. Confirm the site, or name the error with
  a mapper, such as `result.map_err(Error::Scan)?`, which returns `Error::Scan` directly.
* The `?` sites of a closure passed to `.and_then(..)`, `.or_else(..)`, `.try_for_each(..)` or a
  sink stay the closure's, while the closure's value is checked at the fn's own depth. So in
  `foo().and_then(|x| { x.a?; Err(e) })?`, `Err(e)` is a site at the fn's own depth and `x.a?` a
  site in a closure.
* A closure or async block whose value is a plain `Result` value, such as
  `tokio::spawn(async move { result })`, isn't reported, since its value isn't shaped like an error.
* A `break Err(..)` value of a loop isn't reported.
* A scope's type isn't inferred, so a closure, an async block or a `try` block that returns an
  `Option` reports its `?` sites unless its return type is written, its value or a `return` value
  is `Some(..)` or `None`, or the method it is passed to needs an `Option`, as `.filter_map(..)`
  does. So `.map(|x| { let p = x.parent?; p.checked_add(1) })` reports `x.parent?`. Confirm the
  site, or write the closure's return type.
* Name bindings are flat per fn, not scoped to blocks or closures: a `let` inside a nested block or
  a closure replaces the outer binding of the same name for the rest of the fn. So in
  `let r = load(); items.iter().map(|x| { let r = x.res.clone(); r }); r?`, the last `r?` is an
  opaque site instead of a forward of `load`. Rename the inner binding. Only the origins that
  messages name end with their block: in
  `let date = load(); if c { let date = other()?; .. } else { date?; .. }`, `date?` is an opaque
  site, and its message says that `date` is bound from `load()`.
* A `let` closure that the fn calls, such as `let attempt = |x| { load(x)?; .. }; attempt(1)?`,
  keeps its sites in a closure until
  [y-scope/yscope-linter#22](https://github.com/y-scope/yscope-linter/issues/22) checks its body at
  the call. When the closure's value isn't a call, such as `|x| { load(x)?; Ok(1) }`, the call
  `attempt(1)?` is itself an opaque site at the fn's own depth, even if every error in the closure
  is named.
* A call of a callback in a field, such as `(self.on_archive)(..)?`, is an opaque site.
* A `let` of an `if` or a `match` whose branches are different calls isn't a binding of the calls,
  so `r` after `let r = if c { a() } else { b() };` is an opaque site. Return the calls from the
  branches, or apply `?` in them.
* A method of an error received as a value, such as `Err(error.in_archive(..))` after
  `if let Some(error) = run.error.take()`, is an opaque site.
* `.ok_or_else(f)` with a `let` closure `f`, such as `let invalid = || self.invalid(..);`, is an
  opaque site, while `Err(invalid())` returns the error that the helper builds. Write the closure
  in place: `.ok_or_else(|| self.invalid(..))`.
* `.context(..)` on an `Option` can't be told apart from `.context(..)` on a `Result`, so
  `x.context("..")?` on a variable or a field is an opaque site even when `x` is an `Option`, such
  as `options.default_database.clone().context("..")?`. Its message names the value the adaptor is
  on, as for a `Result`. Confirm the site with a reason that says the value is an `Option`.
* A trailing `allow` on the `fn` line of a one-line fn is in the fn's header, so it can't confirm a
  site on that line. Split the fn, and put the `allow` above the site's statement.
* A trailing `allow` covers only its own line, so on the last line of a statement that spans
  several, it doesn't confirm a site on an earlier line of the statement. Put the `allow` on its own
  line above the statement instead.
