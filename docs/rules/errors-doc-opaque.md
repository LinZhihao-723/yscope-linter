# `errors-doc-opaque`

Code: `DOC005`, in the `DOC` set. See the [rule index](README.md) for the codes of all rules.

[`errors-doc`](errors-doc.md) checks an error site only when it can name the error's source: a call,
a variable bound to a call, or an error built in place. Every other site is an opaque site, such as
`res?` on a variable, `handle.await?` on a task handle that the fn receives or `Err(e)` of a value.
`errors-doc` asks for no bullet for an opaque site, so this rule reports each one, and a reviewer
confirms that its errors are documented: each opaque site of a documented fn, at every depth of its
body, is a finding until a suppression that covers its statement confirms it, with a reason. The
rule also checks that the fn's `# Errors` section has a `## Forwarded from values` subsection
exactly when it has a confirmed site at its own depth, as
[`Forwarded from values`](#forwarded-from-values) describes.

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

The `pending?` site sends its error to the fn's caller, so the reviewer documents it under
`## Forwarded from values` in `# Errors`, and confirms the site. The `res?` site sends its error to
an item of the returned iterator, so its confirmation says where that error goes:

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
* [`Forwarded from values`](#forwarded-from-values)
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
| `?` on a variable, a parameter, a field, an index or a dereference, also behind a [future wrapper](errors-doc.md#future-wrappers) | `res?`, `self.pending?`, `Box::pin(self.fut).await?` |
| A returned variable, field, index or dereference | `result` at the fn's tail |
| An awaited task that `errors-doc` can't trace to its spawn call, with its join error | `handle.await?` on a parameter, a field or an item of a collection, `Listener::spawn(a, b).await?` |
| The outer `?` of `x??`, except for `timeout(..)`, also run by `block_on(..)`, and a traced task, also run by a timeout | `handle.await??` on an untraced handle |
| The outer `?` of a traced task that runs what `errors-doc` can't name, such as a field, an imported fn named by an unqualified path, a fn of a nested module or a local binding | `tokio::task::spawn_blocking(compute).await??` with a `compute` of `#[cfg(test)] mod tests` |
| A returned `x?`, whose value is the `Result` inside `x`, except for `timeout(..)`, a traced task and `Err(..)?` | `handle.await.map_err(Error::Join)?` at the fn's tail, on an untraced handle |
| A call whose callee can't be named | `(self.callback)(..)?` |
| A `try_join!` future that isn't a call, a macro or an async block | `fut` in `tokio::try_join!(fut, load())?` |
| `?` on a `select!` or a `try_join!` whose arguments the rule can't parse | `tokio::select! { .. }?` |
| A `?` in a macro whose arguments the rule can't parse | `tracing::info!(id = ?id, "{}", load()?)` |
| `Err(..)` of a value, or of a converted value, other than an operator expression returned from the fn | `Err(e)`, `Err(e.into())`, `Err(a + b)?` |
| An adaptor on a value that the rule can't resolve | `x.map_err(to_status)?`, `value.context("..")?`, `x.ok_or(e)?` |
| A sink whose items the rule can't trace | `items.collect::<Result<Vec<_>, _>>()?` |
| A value method that may return the receiver, except `.expect(..)` and `.unwrap()` on a traced join, also bound with `let` | `cached.clone()?`, `x.unwrap_or(y)?` |

Sites are reported at every depth of the fn's body:

* The body itself, including the tail async block of a fn that returns an `impl Future`, the
  closures it runs in place, the `let` closures it calls by name in a return position, as [Closures
  called by name](errors-doc.md#closures-called-by-name) describes, and the async blocks it awaits
  directly, also behind a [future wrapper](errors-doc.md#future-wrappers), such as
  `async { .. }.await?` or `Box::pin(async { .. }).await?`, the future of
  `timeout(d, async { .. }).await??`, an async block that `try_join!` awaits, or one that
  `block_on(..)` runs. So are the closures and async blocks passed to a call in a return position,
  as [Closures passed to a call](errors-doc.md#closures-passed-to-a-call) describes, and the closure
  or async block of a spawned task that the fn awaits or joins in a return position, as [Spawned
  tasks](errors-doc.md#spawned-tasks) describes. Their errors leave the fn, unless the closure
  declares a return type that isn't a `Result`, such as `|| -> Ctx { .. }`. So do the in-place
  scopes bound with `let`, such as `let r = async { .. }.await;`, `let r = (|| { .. })();` or
  `let r = inner(1);` of a `let` closure `inner`, and the plain blocks bound with `let` without
  `mut`, such as `let r = { .. };`, when a later `r?`, `return r` or tail `r` passes the value on,
  under error adaptors such as `.context(..)` but not `.map_err(..)`, and for a `let` closure's call
  and a plain block, not `.context(..)` or `.with_context(..)` either. The binding itself is then no
  site. A later `let`, `for`, `if let`, `while let` or `match` arm that binds `r` again hides the
  first binding where its own binding is in scope, except a `let` that passes `r` on under those
  adaptors, such as `let r = r.map(..);`, which keeps it. A value that leaves only through
  `r.map_err(f)` has its errors mapped, so the scope stays nested, as in
  `async { .. }.await.map_err(f)?`, and so does a `let` closure's value that leaves through
  `r.context(..)`, as in `inner(1).context(..)?`.
* Other closures, such as the ones passed to iterator and stream adaptors, to a call whose result
  the fn handles itself, or to a `tokio::spawn` whose task the fn doesn't await, the `let` closures
  whose calls the fn handles itself or maps with `.context(..)`, `.with_context(..)` or
  `.map_err(..)`, async blocks, `try` blocks and the bodies of `stream!` and `try_stream!`. Their
  errors leave the closure or the block, and go wherever the closure's value goes.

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
* A call of an [error factory](errors-doc.md#what-builds-an-error) in `Err(..)`, `.ok_or(..)` or
  `.ok_or_else(|| ..)`, and a factory named in `.ok_or_else(..)`:
  `let too_large = || Error::TooLarge { max }; x.ok_or_else(too_large)?`.
* A call of a [builder that `errors-doc` can't read](errors-doc.md#builders-the-rule-cant-read), a
  callable parameter or a fn of another file, in `Err(..)`, `.ok_or(..)` or `.ok_or_else(|| ..)`,
  and such a builder named in `.ok_or_else(..)`, also by reference: `x.ok_or_else(not_found)?`,
  `x.ok_or_else(&not_found)?`, `x.ok_or_else(errors::missing)?`.
* A literal or a message built in place: `Err(())`, `Err(false)`, `x.ok_or(())?`,
  `Err(format!(..))`, `Err("closed".to_owned())`.
* The forwarding arms of a `match` or an `if let` on a call, or on a variable bound to one, also
  through `&`: a catch-all `r => r?`, any use of the name of a `match` arm that binds the whole
  value, which forwards the call as a use of a `let` binding of it does, while no earlier arm such
  as `Err(_)` takes every error, such as
  `match fs::remove_file(p) { Err(e) if e.kind() == NotFound => Ok(()), r => r }` or
  `r => { r.context("writing")?; }`, as [What forwards](errors-doc.md#what-forwards) describes, and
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
* A variable bound with `let` without `mut` to a value that is always `Ok(..)`, also as a block's
  tail or in every branch of an `if` with an `else` or of a `match` that doesn't diverge:
  `let len = Ok(items.len()); len?`.
* An operator expression that `Err(..)` returns from the fn without `?`, also through a `let`
  binding without `mut`: a tail `Err(limit - reserved)`, `return Err(total);` after
  `let total = reserved + usage;`.
* A call of a type's constructor fn bound with `let`:
  `let to_decode_error = DecodeError::new; Err(to_decode_error(e))`.
* The result of a traced task, bound with `let` or under a timeout: `let r = h.await.expect(..); r`,
  `let r = h.await?; r?`, and the third `?` of `timeout(d, h).await???`.
* The `Ok(r)` of a `match` arm or an `if let` on a timeout of a future that `errors-doc` traces:
  `match timeout(d, async { .. }).await { Ok(r) => r?, Err(_) => .. }`.
* A call of `context` or `with_context` with no argument or several, such as a same-file
  `self.context()?`, which forwards the method.
* A [future wrapper](errors-doc.md#future-wrappers) around a call, a variable bound to one or a
  callable parameter: `Box::pin(load()).await?`, `let f = std::pin::pin!(load()); f.await?`,
  `let f = load(); Box::pin(f).await?`, `Box::pin(fut).await?`, and the inner `?` of a wrapped
  `timeout(..)`: `Box::pin(timeout(d, load())).await??`.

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
* A task that `errors-doc` can't trace: "the join error of `h`, bound from `Listener::spawn(..)`".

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

## `Forwarded from values`

A confirmed site at the fn's own depth sends errors that `# Errors` documents under
`## Forwarded from values`, or `### Forwarded from values` in a `## Errors` section. The rule checks
that the subsection is there exactly when the fn has such a site:

* A fn with at least one confirmed site at its own depth needs the subsection, and gets a finding at
  its `# Errors` header without it. The fn's own depth is its body, the closures it runs in place,
  the `let` closures it calls by name in a return position, the async blocks it awaits directly, the
  tail async block of a fn that returns an `impl Future`, the closures passed to a call in a return
  position and what an awaited traced task runs, as [Which sites are
  reported](#which-sites-are-reported) lists them.
* A fn with the subsection but no confirmed site at its own depth gets a finding at the
  subsection's header: either it has no site at its own depth, or none of its sites there is
  confirmed. In the second case, each unconfirmed site also has its own finding.

Only a statement-level confirmation counts, an `allow` that [Confirming a site](#confirming-a-site)
accepts. A site in a nested scope, such as the closure of `.map(..)` or the async block of a task
that the fn spawns without awaiting it, doesn't count either, confirmed or not: its errors leave the
closure or the block, and are documented where that value goes, such as the `## Errors` subsection
of `# Returns` for the items of a returned stream. The finding of an unneeded subsection names the
confirmed sites in nested scopes, if there are any.

The check applies to every section shape. A section without subsections and an empty section have
no `Forwarded from values` subsection, so a confirmed site at the fn's own depth makes them get the
finding too, beside the finding that [`errors-doc`](errors-doc.md#diagnostics) reports for their
shape. A header whose title only resembles the subsection's, such as `## Forwarded From Values:`,
or that is at the wrong level, counts as the subsection, and `errors-doc` reports its format. The
subsection's bullets aren't read: without types, they can't be matched with the sites, so a
reviewer checks them.

Trait method declarations have no body and are not checked; trait default methods are. A facade fn
that disables `errors-doc` with `allow-item(errors-doc)`, as the last item of [Known limits and when
to suppress](errors-doc.md#known-limits-and-when-to-suppress) describes, is still checked by this
rule.

These findings can't be suppressed: they are on the docstring, in the fn's header, where an `allow`
of this rule is rejected, as is every broader form. Fix the section, or the confirmations.

Confirming only `pending?` in the first example above, without documenting its errors, reports the
missing subsection, beside the finding of the unconfirmed `res?`:

```console
$ yscope-linter example.rs
example.rs:3:1: DOC005 errors-doc-opaque: `messages` forwards errors from values at 1 confirmed opaque site on line 11, but `# Errors` has no `## Forwarded from values` subsection; add it as the last subsection, and describe those errors in it
example.rs:13:22: DOC005 errors-doc-opaque: `res?` forwards an item of `cursor`, bound from `store.open()`, in a closure, which `errors-doc` can't attribute; confirm that its errors are documented where they go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)`
```

With the subsection of the second example, the fn is clean. If `pending?` is then rewritten as
`pending.map_err(Error::Pending)?` and its `allow` removed, the subsection documents nothing that
leaves the fn, and `errors-doc` asks for a bullet for `Error::Pending` instead:

```console
$ yscope-linter example.rs
example.rs:9:1: DOC005 errors-doc-opaque: `messages` has no opaque site at its own depth, so `## Forwarded from values` documents no error that leaves it; remove the subsection (its confirmed opaque site on line 18 is in a closure or block that `messages` doesn't run directly, whose errors are documented where its value goes)
example.rs:15:36: DOC002 errors-doc: `messages` returns [`Error::Pending`] directly, but `Returned directly` has no bullet for it; add "* [`Error::Pending`] if ..."
```

## Diagnostics

Every diagnostic has the code `errors-doc-opaque`.

| Message | Cause | Fix |
| ------- | ----- | --- |
| `` <site>, which `errors-doc` can't attribute; confirm that `# Errors` documents its errors with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)` `` | An opaque site at the fn's own depth, whose errors leave the fn. | Check that `# Errors` documents its errors and confirm it, or name its source. |
| `` <site>, in <scope>, which `errors-doc` can't attribute; confirm that its errors are documented where they go with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement, or name its source, such as with `.map_err(..)` `` | An opaque site in a nested scope. `<scope>` is "a closure", "an async block", "a `try` block" or "a `stream!` or `try_stream!` body". | Confirm it, or name its source. |
| `` `<fn>` forwards errors from values at <N> confirmed opaque sites on lines <lines>, but `# Errors` has no `## Forwarded from values` subsection; add it as the last subsection, and describe those errors in it `` | A confirmed site at the fn's own depth, and no `Forwarded from values` subsection. At the `# Errors` header. For a section without subsections or an empty section, the advice is "add it". | Add the subsection, and document the sites' errors in it. |
| `` `<fn>` has no opaque site at its own depth, so `## Forwarded from values` documents no error that leaves it; remove the subsection `` | A `Forwarded from values` subsection in a fn without a site at its own depth. At the subsection's header. | Remove the subsection, or move its errors where they go. |
| `` `<fn>` has `## Forwarded from values`, but its opaque site at its own depth isn't confirmed; confirm the site with `// yscope-linter: allow(errors-doc-opaque): <reason>` on its statement if the subsection documents its errors, or remove the subsection `` | A `Forwarded from values` subsection in a fn whose one site at its own depth is unconfirmed. With several sites: "but none of its <N> opaque sites at its own depth is confirmed; confirm each site whose errors the subsection documents with ..". At the subsection's header. | Confirm the sites the subsection documents, or remove it. |

`<site>` describes the site and its origin, such as "`` `res?` forwards an item of `cursor`, bound
from `store.open()` ``". The heading names follow the section's level, such as `## Errors` and
`### Forwarded from values`. When the fn has confirmed sites in nested scopes, the findings of an
unneeded subsection end with a note that names their lines, such as "(its confirmed opaque site on
line 18 is in a closure or block that `messages` doesn't run directly, whose errors are documented
where its value goes)".

With `--diff` or `FILE:RANGES`, a diagnostic is kept when any line of its fn is selected, from its
first attribute or doc line to its closing brace, so a change to the fn's body also reports a
missing or unneeded subsection.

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

5. For each fn with a confirmed site at its own depth, add a `## Forwarded from values`
   subsection after the other subsections, and describe the sites' errors in it, such as
   ``* The store's pending error, as [`Error::Pending`].``. Its content isn't read; see
   [`Forwarded from values`](errors-doc.md#forwarded-from-values).
6. Move the bullets that `errors-doc` now reports as stale beside an opaque site under
   `## Forwarded from values`, when their errors leave the fn through the site's value: a join error
   head such as ``[`tokio::task::JoinError`]`` beside a task handle that the fn receives, and the
   `Forwarded from calls` bullets of the calls whose results reach the fn as values, such as the
   futures of `select!` arms and of `tokio::join!(..)`, or a task spawned by another fn whose handle
   the fn awaits. Or rewrite the site with a mapper, such as `result.map_err(Error::Scan)?`, so that
   `errors-doc` checks it. A later change may move the bullets of `select!` arms and
   `tokio::join!(..)` back.
7. Remove `## Forwarded from values` where the fn has no confirmed site at its own depth, or
   confirm the sites whose errors it documents.

`errors-doc` traces the sources of more sites than it used to: a task handle run by a timeout, a
plain block or a value that is always `Ok(..)` bound with `let`, a type's constructor fn bound with
`let`, an operator expression returned in `Err(..)`, the `Ok(r)` of a timeout, a bound task result,
a `context()` call that isn't anyhow's, and a callable parameter or a fn of another file named in
`.ok_or_else(..)`, whose error a [`returned from` bullet](errors-doc.md#builders-the-rule-cant-read)
documents. The confirmations of those sites are then reported as unused (`LNT003`), and a
`## Forwarded from values` subsection that only they needed, such as one that said there are none,
as unneeded: remove both, and add the bullets that `errors-doc` asks for.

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
* A nested closure or async block whose value is a plain `Result` value, such as the async block of
  a `tokio::spawn(async move { result })` that the fn doesn't await, isn't reported, since its value
  isn't shaped like an error. Neither is the plain value of a closure passed to a call, such as the
  `x` of `retry(|| x)`, which may be the call's `Ok` value.
* A `break Err(..)` value of a loop isn't reported.
* A scope's type isn't inferred, so a closure, an async block or a `try` block that returns an
  `Option` reports its `?` sites unless its return type is written, its value or a `return` value
  is `Some(..)` or `None`, or the method it is passed to needs an `Option`, as `.filter_map(..)`
  does. So `.map(|x| { let p = x.parent?; p.checked_add(1) })` reports `x.parent?`. Confirm the
  site, or write the closure's return type.
* A `let` closure or a closure that runs in place, called under `.context(..)`, `.with_context(..)`
  or `.map_err(..)`, keeps its sites to itself. When its value isn't a call, such as
  `|x| { load(x)?; Ok(1) }`, the call `inner(1).context(..)?` is itself an opaque site at the fn's
  own depth, even if every error in the closure is named. Call it without the adaptor, or confirm
  the site.
* A call of a callback in a field, such as `(self.on_archive)(..)?`, is an opaque site.
* A `let` of an `if` or a `match` whose branches are different calls isn't a binding of the calls,
  so `r` after `let r = if c { a() } else { b() };` is an opaque site. Return the calls from the
  branches, or apply `?` in them. So is `r` after a `let mut` of a plain block or of a value that is
  always `Ok(..)`, after a `let` of a labeled block, and after a `let` of an `if` with a branch that
  isn't `Ok(..)`, as in `let r = if c { Ok(1) } else { load() };`.
* The `Ok(r)` of a `match` or an `if let` on a timeout is an opaque site when the future is a task
  handle, a field or a parameter, as in
  `match timeout(d, &mut self.reply).await { Ok(r) => r?, .. }`, and when the pattern is nested, as
  in `Ok(Ok(v))`, or a `let`-`else`.
* A method of an error received as a value, such as `Err(error.in_archive(..))` after
  `if let Some(error) = run.error.take()`, is an opaque site.
* `.ok_or_else(f)` with a `let` closure `f` that isn't an
  [error factory](errors-doc.md#what-builds-an-error), such as `let invalid = || self.invalid(..);`,
  is an opaque site, while `Err(invalid())` returns the error that the helper builds. Write the
  closure in place: `.ok_or_else(|| self.invalid(..))`.
* `.context(..)` on an `Option` can't be told apart from `.context(..)` on a `Result`, so
  `x.context("..")?` on a variable or a field is an opaque site even when `x` is an `Option`, such
  as `options.default_database.clone().context("..")?`. Its message names the value the adaptor is
  on, as for a `Result`. Confirm the site with a reason that says the value is an `Option`. On a
  call, such as `map.get(k).context("..")?`, the context is no site: it forwards the call, whose
  `errors-doc` bullet stands for the `None` case, as [Contexts and `anyhow`
  fns](errors-doc.md#contexts-and-anyhow-fns) describes.
* A trailing `allow` on the `fn` line of a one-line fn is in the fn's header, so it can't confirm a
  site on that line. Split the fn, and put the `allow` above the site's statement.
* A trailing `allow` covers only its own line, so on the last line of a statement that spans
  several, it doesn't confirm a site on an earlier line of the statement. Put the `allow` on its own
  line above the statement instead.
