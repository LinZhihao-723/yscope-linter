# yscope-linter

`yscope-linter` checks the y-scope Rust style rules that neither rustfmt nor clippy can check:

* Comment paragraphs are filled greedily, so no line leaves room for the next line's first word.
* A fn's `# Errors` docstring section matches its body: it lists every error the fn returns directly
  and every function whose errors it forwards, and nothing else.
* The items of a module and of an inherent impl block follow the symbol ordering convention.
* A `# Type Parameters` section documents every generic parameter of an item.
* A `# Parameters` section documents every parameter of a trait method declaration, and appears
  nowhere else.
* A `# Returns` section of a fn that returns a tuple introduces the tuple with a fixed sentence and
  lists one bullet per element.
* Every error site whose source the `# Errors` check can't name, such as `res?` on a variable, is
  confirmed by a reviewer with a suppression on its statement.

It reads the source only, without building the crate, so it can lint a whole repository, the
packages of a cargo workspace, or only the lines a pull request changes.

## Rules

| Code | Name | What it checks |
| ---- | ---- | -------------- |
| `DOC001` | [`comment-greedy-wrap`](docs/rules/comment-greedy-wrap.md) | Every `//`, `///` and `//!` comment paragraph is filled greedily to the width (100 columns by default). |
| `DOC002` | [`errors-doc`](docs/rules/errors-doc.md) | The `# Errors` section of a fn's docstring documents every error the fn returns directly under `## Returned directly`, every function whose errors it forwards under `## Forwarded from calls`, with an `as` clause for an explicit mapping, and nothing it doesn't; `## Forwarded from values` holds the errors it can't attribute. |
| `DOC003` | [`type-params-doc`](docs/rules/type-params-doc.md) | A documented item with generic parameters has a `# Type Parameters` section with one bullet per type, lifetime and const parameter, and nothing else. |
| `DOC004` | [`trait-params-doc`](docs/rules/trait-params-doc.md) | A documented trait method declaration has a `# Parameters` section with one bullet per parameter, and no other item has a `# Parameters` section. |
| `DOC005` | [`errors-doc-opaque`](docs/rules/errors-doc-opaque.md) | Every error site of a documented fn whose source `errors-doc` can't name, such as `res?` on a variable, is confirmed by a statement-level `allow` with a reason, and `# Errors` has a `## Forwarded from values` subsection exactly when a site at the fn's own depth is confirmed. |
| `DOC006` | [`tuple-returns-doc`](docs/rules/tuple-returns-doc.md) | The `# Returns` section of a documented fn that returns a tuple, or a `Result` of one, starts with "A tuple containing:" or "A tuple on success, containing:" and lists one bullet per element. |
| `ORG001` | [`symbol-order`](docs/rules/symbol-order.md) | The items of each module are grouped by visibility (`pub` first, private last), and within a group ordered consts, statics, types, then fns, with each type directly followed by its impl blocks. Inside an inherent impl, associated consts come before fns, and `pub` fns before private ones. |

Each rule has a stable code: a set prefix, `DOC` for comments and docstrings or `ORG` for code
organization, and a number. A code is never renumbered or reused, and a removed rule is deprecated
instead. See the [rule index](docs/rules/README.md) for the naming standard and the deprecation
policy.

A rule can be silenced for a line, a statement, a comment block, an item, a region or a file with a
suppression comment that gives a reason. See [Suppression comments](docs/suppression.md). A site of
`errors-doc-opaque` is confirmed only by an `allow` that covers its statement and names the rule by
its name or code.

> [!IMPORTANT]
> `errors-doc` (`DOC002`) checks a new `# Errors` format, phase A of
> [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23). A run that passed
> before fails until its sections are rewritten in [the section
> format](docs/rules/errors-doc.md#the-section-format):
>
> * The `Returns an error if:` list is replaced by the subsections `## Returned directly`,
>   `## Forwarded from calls` and `## Forwarded from values`, and isn't recognized: a section
>   without subsections documents nothing, so each of its bullets is reported as outside the
>   subsections, and each error that its fn returns or forwards is reported as missing.
> * A forwarded call is documented by ``[`f`]'s errors.`` under `## Forwarded from calls`. A
>   bullet in any other wording, such as ``Forwards [`f`]'s return values on failure.``, documents
>   nothing and gets a generic format finding, as does a head followed by `converted from` or
>   `wrapping` instead of an `as` clause, which documents only the head. Prose links, links in a condition and variant bullets no longer
>   document a forwarded call: a call whose errors are mapped, such as with `.map_err(Error::Sql)`,
>   needs ``[`f`]'s errors, as [`Error::Sql`].``, and a head under `## Returned directly` for the
>   mapped variant, or one that names the function, is reported as misplaced, or for removal beside
>   the call's bullet.
> * The `as` clause is required for an explicit mapping and rejected for an implicit `?`:
>   `.map_err(Into::into)` and `.map_err(X::from)` need ``as [`E`]`` or ``as [`X`]``, `.context(..)`
>   outside an `anyhow` fn needs ``as [`anyhow::Error`]``, an unresolved mapper needs an `as` clause
>   with a link, and an explicitly converted error needs ``[`X::V`], as [`E`], if ..`` under
>   `## Returned directly`. Types are matched strictly, so a local `Error` converted into
>   `anyhow::Error` needs ``as [`anyhow::Error`]``, and ``as [`Error`]`` doesn't document that
>   conversion. A call bound with `let` keeps the mapping of its adaptor, so
>   `let r = f().map_err(Error::Io); r?` needs the `as` clause too, and a `.map_err(..)` or a
>   context after `.and_then(..)` maps the errors of both sides. A mapper qualified by a module,
>   such as `other::to_status`, is unresolved. Each mapping of a call needs its own bullet, and a
>   bullet whose `as` clause fits no mapping is reported, even beside a bullet that fits.
> * A code span names only a parameter of the fn: `` `load`'s errors. `` for a function `load` is
>   reported, and so is a bullet that names a `let` closure of the body.
> * A macro whose `Result` leaves the fn, such as `write!(f, "..")?`, a tail `writeln!(..)` or
>   `write!(..).map_err(Error::Fmt)?`, is a callee like a fn: it needs a bullet that names it with
>   its `!`, ``[`write!`]'s errors.``, and is no longer an `errors-doc-opaque` site. A bullet for
>   `write` doesn't document the macro `write!`, nor the other way round.
> * `Result<T>` under a `use anyhow::Result;` of the file or of an inline module around the fn is
>   an `anyhow` fn, as `anyhow::Result<T>` is.
> * A trait method declaration's section is either only a `## Returned directly` subsection or
>   exactly `Implementations document their errors.`; other prose is reported.
> * An `# Errors:` header with a colon is reported, and every `errors-doc` message is reworded, so
>   a parser of the messages needs updating.
>
> Phases B and C of [#23](https://github.com/y-scope/yscope-linter/issues/23) follow, in the notes
> below.

> [!IMPORTANT]
> Phase B of [#23](https://github.com/y-scope/yscope-linter/issues/23) checks
> `## Forwarded from values` and stops opaque sites from keeping bullets. A run that passed before
> may fail:
>
> * `errors-doc-opaque` (`DOC005`) requires `## Forwarded from values` when a statement-level
>   `allow(errors-doc-opaque)` or `allow(DOC005)` confirms an opaque site at the fn's own depth:
>   its body, the closures it runs in place, the async blocks it awaits directly and the tail async
>   block of an `impl Future` fn. The finding is at the `# Errors` header. A fn that has the
>   subsection without such a site gets a finding at the subsection's header. Unconfirmed sites,
>   and sites in closures and async blocks that the fn doesn't run directly, don't count. The
>   subsection's content isn't read, and these findings can't be suppressed.
> * `errors-doc` keeps no stale bullet beside an opaque site or an unresolved mapper:
>   * a `## Returned directly` bullet is stale beside a mapper, a helper or a conversion that the
>     rule can't resolve, such as `send().map_err(to_status)?`, whose errors go in the `as` clause
>     of the call's bullet, which is still required;
>   * a head that names an error type other than the fn's own, such as
>     ``[`tokio::task::JoinError`]`` beside `handle.await??`, is stale; a qualified head whose last
>     segment is the own type's name, such as ``[`sqlx::Error`]`` in a `Result<T, Error>` fn, is
>     still taken as the own type;
>   * a `## Forwarded from calls` bullet is stale for a function that:
>     * the body only mentions;
>     * another fn of the file calls, such as the task fn of a handle the fn receives;
>     * the body calls for the future of a `select!` arm or of `tokio::join!(..)`;
>     * the fn spawns, such as the `upload` of `tokio::spawn(upload(job))`;
>     * the body calls inside a macro whose arguments the rule can't parse, such as the `load` of
>       `tracing::info!(id = ?id, "{}", load()?)`.
>
>   Beside an opaque site at the fn's own depth, these findings say that the bullet may move under
>   `## Forwarded from values`.
> * A `# Errors` section without subsections, or an empty one, is told to add
>   `## Forwarded from values` only when the fn has an opaque site at its own depth, not for any `?`
>   of its body. So a `?` in a `try_stream!` or `stream!` body that the rule can't parse, a `?`
>   token of a macro that isn't a postfix `?`, such as the `?Sized` of
>   `m! { impl ?Sized for X {} }`, and `Ok` passed as a callable, as in
>   `o.map_or_else(|| Ok(0), Ok)`, no longer make a fn fail, and an opaque site in an async block
>   that the fn awaits directly now does.
> * `DOC005` and `errors-doc` have new messages, so a parser of the messages needs updating.
>
> To migrate: add `## Forwarded from values` after the other subsections of each fn with a confirmed
> site at its own depth, and describe the sites' errors in it; move the bullets that `errors-doc`
> now reports as stale there when their errors reach the fn through the site's value, or rewrite the
> site with a mapper, such as `.map_err(Error::Scan)?`; and remove the subsection where nothing at
> the fn's own depth is confirmed. See
> [`errors-doc-opaque`](docs/rules/errors-doc-opaque.md#migrating). Phase C, in the note below,
> attributes the join error and the task's errors of a traceable spawned task, which moves them back
> under `## Returned directly` and `## Forwarded from calls`, and checks the closures passed to
> calls. The sites of a `let` closure that the fn calls by name in a return position are at its own
> depth too, as a later note describes. The bindings of `select!` arms and the outputs of
> `tokio::join!(..)` stay opaque; attributing them to their futures is a later change, which may
> move their bullets back under `## Forwarded from calls`.

> [!IMPORTANT]
> Phase C of [#23](https://github.com/y-scope/yscope-linter/issues/23) checks the closures passed to
> calls, spawned tasks and pass-through helpers. A run that passed before may fail:
>
> * A closure or an async block passed to a call in a return position, such as the closure of
>   `retry(3, || ..)`, is part of the fn when it has an exit. Its calls and the errors it builds
>   need bullets beside the call's bullet, mapped as the call's adaptor maps the call, and its
>   opaque sites are at the fn's own depth, so a confirmed one requires `## Forwarded from values`.
>   A `let` closure passed by name and an async block written in the call count too. The rule
>   assumes that the function passes the closure's errors on unchanged; where it doesn't, suppress
>   the call's findings with a statement-level `allow(errors-doc)` whose reason says what the
>   function does. A call or macro that is the closure's value counts as an exit, unless the file
>   declares the call to return something other than a `Result`, as
>   [#35](https://github.com/y-scope/yscope-linter/issues/35) adds below, so `run(|x| x.len())` in
>   a return position requires ``[`len`]'s errors.``, and `run(|| json!(x))` requires
>   ``[`json!`]'s errors.``, or a declared return type of the closure. A bullet for the call no
>   longer stands in for the closure's errors, nor the other way around, and the message "`f`
>   forwards errors from `g`, whose closures return .." is gone. A closure's value no longer spells
>   the call, so ``[`Client::start_job`]'s errors.`` no longer documents
>   `call_with_retry(cfg, || client.start_job(..))`.
> * A spawned task that the fn awaits or joins in a return position, spawned with one argument
>   directly or through a `let`, is traced. Its join error needs the head
>   ``[`tokio::task::JoinError`]``, or ``[`std::thread::Result`]`` for a joined thread, under
>   `## Returned directly`, with an `as` clause when the fn maps it, such as
>   ``[`tokio::task::JoinError`], as [`Error::TaskJoin`], if ..``. A head that names the mapping's
>   target, such as ``[`Error::TaskJoin`] if ..``, is reported. The task's own error is forwarded
>   from what the task runs, so ``[`upload`]'s errors.`` is required for
>   `tokio::spawn(upload(job))`, also as `tokio::spawn(upload(job).in_current_span())`, and its
>   closure or async block is checked as the fn's own. A bullet for the spawn fn is stale. The
>   opaque sites of the `.await` are gone, so their confirmations are reported as unused
>   (`LNT003`), and `## Forwarded from values` may become unneeded.
> * A `let` inside a block, a closure or an async block binds its name only until that scope ends.
>   So after `let r = load(); { let r = other(); .. }`, a later `r?` forwards `load` and needs its
>   bullet, where it was an opaque site before, and a handle or a callable parameter shadowed in an
>   inner scope stays what it was outside it. A variable assigned after its `let`, such as the `r`
>   of `let mut r = first(); if c { r = second(); } r`, is an opaque site, where it forwarded
>   `first` before, unless each assignment is a call of the same callee with the same error
>   adaptor, such as the `r = attempt();` of a retry loop.
> * A pass-through helper needs the location, signature, body and call site that [Pass-through
>   helpers](docs/rules/errors-doc.md#pass-through-helpers) lists. Any other helper given a call's
>   error, such as an `async` helper, a `self.` method, a helper given the error of a `let`-`else`,
>   or `wrap` in `Err(e) => Err(wrap(e))` with `fn wrap(e: sqlx::Error) -> Error`, maps the call's
>   error: the call's bullet needs the errors it builds as `as` targets, such as
>   ``[`insert`]'s errors, as [`Error::Sql`].``, in place of ``[`Error::Sql`] if ..``.
> * An error-building helper, such as the `invalid` of `Err(invalid(path))`, is resolved only when
>   it is a free fn of the file or an inherent fn of the fn's own type, called as `Self::name(..)`
>   or by the type's name, that isn't `async`, returns a plain error type, and builds an error in
>   every branch. Otherwise only its return type is known, so a `self.` method, a `let` closure or a
>   trait method no longer gives its variants.
> * An async block that `block_on(..)` runs, such as `rt.block_on(async { .. })`, runs in place, so
>   its calls and errors need bullets.
> * `errors-doc` has new messages, "`f` returns [`X`] directly, mapped into [`E::V`], .." and
>   "[`E::V`] is what `f` maps [`X`] into; ..", so a parser of the messages needs updating.
>
> To migrate: document the calls and errors of each closure passed to a call beside the call's
> bullet, or suppress the call's findings where the function doesn't pass the closure's errors on;
> give each traced task's join error its fixed head, with the mapping's target in an `as` clause,
> move the bullets of the task's calls back under `## Forwarded from calls`, and remove the unused
> confirmations; and turn the plain bullets of calls whose helper is now a mapper into bullets with
> `as` targets. See [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#22](https://github.com/y-scope/yscope-linter/issues/22) runs a `let` closure that the fn calls
> by name in a return position as part of the fn, as it runs a closure called on the spot, and
> reports the calls of a `let` binding of a fn path. A run that passed before may fail:
>
> * A `let` closure called by name in a return position, such as `inner` in
>   `let inner = |x| { load(x)?; store(x) }; inner(1)?`, or whose error a `match` or an `if let` on
>   the call passes on, as in `if let Err(e) = inner(1) { return Err(e); }`, is part of the fn: its
>   calls and the errors it builds need bullets, where only the call in its value did before. So
>   `inner(1)?` now requires ``[`load`]'s errors.`` beside ``[`store`]'s errors.``, and a closure
>   called inside another `let` closure counts too, so
>   `let outer = |x| { inner(x)?; Ok(()) }; outer(1)?` requires both, where it required nothing.
> * The closure's own error adaptors now map its calls, so
>   `let create = |d| create_dir_all(d).context(".."); create(a)?` outside an `anyhow` fn requires
>   ``[`create_dir_all`]'s errors, as [`anyhow::Error`].``, where ``[`create_dir_all`]'s errors.``
>   passed.
> * The closure's opaque sites are at the fn's own depth, so a confirmed one requires
>   `## Forwarded from values`, and an unconfirmed one loses ", in a closure," from its message.
> * The closure's findings are where the call's value leaves the fn: at the call's `?` or at the
>   closure's name, or, for a call bound with `let`, at the `?` of `r?` after `let r = inner(1);`.
>   So an `allow(errors-doc)` goes on that statement, and one on the closure's `let` covers nothing
>   and is reported as unused (`LNT003`).
> * A call of a `let` binding of a fn path, such as `fetch(self, a)?` after
>   `let fetch = Self::load;`, is reported with the new message "`f` calls `Self::load` through
>   `fetch`, a `let` binding that `errors-doc` doesn't follow; call `Self::load` directly", and
>   forwards nothing, so a bullet that only matched the binding's name, such as
>   ``[`Other::fetch`]'s errors.``, is stale.
>
> To migrate: add bullets for the calls and errors of each `let` closure called by name in a return
> position, or whose error a `match` or an `if let` on the call passes on, with the `as` clause of
> the closure's own adaptor; add `## Forwarded from values` for its confirmed opaque sites; move an
> `allow(errors-doc)` from the closure's `let` to the call's statement; and call the fn path of each
> reported binding directly. A call under `.map_err(..)`, `.context(..)` or `.with_context(..)`, or
> whose result the fn handles, keeps the closure's errors to it. See
> [Closures called by name](docs/rules/errors-doc.md#closures-called-by-name).

> [!IMPORTANT]
> [#28](https://github.com/y-scope/yscope-linter/issues/28) treats a future wrapped in
> `Box::pin(..)`, `Box::new(..)`, `pin!(..)`, `.boxed()`, `.boxed_local()` or a tracing wrapper
> such as `.instrument(..)` as the future it wraps, with one list of wrappers for awaited futures,
> async blocks passed to calls and spawned tasks. A run that passed before may fail:
>
> * An awaited, `let`-bound, matched or spawned wrapped call forwards the call, mapped as its
>   adaptor maps it, so `let f = Box::pin(PreparedChild::create(s)); f.await?` requires
>   ``[`PreparedChild::create`]'s errors.``, and `Box::pin(load()).await.map_err(Error::Io)?`
>   requires ``[`load`]'s errors, as [`Error::Io`].``. So does a wrapper that takes its name's own
>   binding, as in `let f = load(); let f = std::pin::pin!(f); f.await?`, and a closure whose value
>   is a wrapped call, when the fn runs the closure's call as a future, as in
>   `let c = || load().boxed(); c().await?`, `let f = c(); f.await?` or `tokio::spawn(c()).await??`.
>   A bullet for the wrapper, such as ``[`Box::pin`]'s errors.``, ``[`boxed`]'s errors.``,
>   ``[`std::pin::pin!`]'s errors.`` or ``[`instrument`]'s errors.``, is stale, and a finding for a
>   tail wrapped call moves to the call's name.
> * A task handle awaited behind a wrapper, as in `Box::pin(tokio::spawn(run())).await??`, is a
>   traced task, so it requires the join error and the bullets of what the task runs, a bullet for
>   the wrapper is stale, and an `allow(errors-doc-opaque)` that confirmed its outer `?` is now
>   reported as unused.
> * A `match` or an `if let` on a binding of a call under an error adaptor, also without a wrapper,
>   as in `let f = load(); match f.map_err(Error::Io) { .. }`, forwards the call, mapped by the
>   adaptor, so it requires ``[`load`]'s errors, as [`Error::Io`].``, and an
>   `allow(errors-doc-opaque)` that confirmed it is now reported as unused.
> * `Box::pin(..)`, `.boxed()` and the other wrappers around a value that isn't a call, a binding of
>   one or a callable parameter, such as `Box::pin(self.fut).await?` or
>   `let f = Box::pin(fut); f.await?` on a parameter that isn't callable, are now `DOC005` opaque
>   sites, where they forwarded the wrapper. So are an async block behind a wrapper bound with
>   `let`, as in `let f = Box::pin(async { .. }); f.await?`, and the bound awaited value of a
>   wrapped binding, as in `let r = Box::pin(f).await; r?`, as `let r = f.await; r?` is.
> * An async block awaited behind a wrapper, as in `Box::pin(async { .. }).await?`, or run behind
>   `pin!(..)`, `Box::new(..)` or a tracing wrapper by `block_on(..)` or `timeout(..)`, as in
>   `rt.block_on(std::pin::pin!(async { .. }))?`, runs in place: its calls and errors need bullets,
>   its opaque sites are at the fn's own depth, and a bullet for the wrapper is stale. Under an
>   error adaptor, as in `Box::pin(async { .. }).await.map_err(Error::Io)?`, or as the value of a
>   closure, as in `let c = || Box::pin(async { .. }); c().await?`, it is classified as the block
>   without the wrapper, so a bullet for the wrapper is stale there too. Under the adaptor, the
>   mapped error is now required under `Returned directly`, as in ``[`Error::Io`] if ..``, where
>   ``[`load`]'s errors, as [`Error::Io`].`` was, as for a block without the wrapper, which [Known
>   limits and when to suppress](docs/rules/errors-doc.md#known-limits-and-when-to-suppress)
>   describes.
> * A closure called in place whose value is an async block behind a wrapper, as in
>   `(|| Box::pin(async { .. }))().await?` or `(|| async { .. }.boxed())().await?`, is now async,
>   so its call is a `DOC005` opaque site, as `(|| async { .. })().await?` is, where it forwarded
>   the block's calls or the wrapper.
> * A wrapper around `timeout(..)`, as in `Box::pin(timeout(d, load())).await??`, forwards the
>   timed-out call at the inner `?`, which was a `DOC005` opaque site, so it requires
>   ``[`load`]'s errors.`` and an `allow(errors-doc-opaque)` that confirmed it is now reported as
>   unused.
> * An async block passed to a call behind `Box::new(..)` or a tracing wrapper, as in
>   `retry(Box::new(async { .. }))` or `retry(async { .. }.instrument(span))`, is now unwrapped too,
>   so its calls and errors need bullets. So is a closure behind a wrapper passed to a call, as in
>   `retry(Box::new(|| ping()))`, run by a task, as in `spawn_blocking(Box::new(|| compute()))`, or
>   bound with `let` and then called or passed by name, as in `let c = Box::new(|| load()); c()?`,
>   where a bullet for `Box::new` or for the closure's name is stale.
> * A task that runs a closure or an async block inside `pin!(..)`, as in
>   `tokio::spawn(std::pin::pin!(async { .. })).await??`, is an opaque site, where it forwarded the
>   macro, such as `std::pin::pin!`.
> * A boxed call of the fn itself, such as `Box::pin(self.walk(child)).await?` in `walk`, is
>   recursion, so a bullet for `Box::pin` or for the fn is stale.
>
> To migrate: replace each wrapper's bullet with a bullet for the wrapped call, with the `as` clause
> of its adaptor; add bullets for the calls and errors of the async blocks and closures that are now
> unwrapped; remove the `allow(errors-doc-opaque)` reported as unused; and confirm the new opaque
> sites, such as `let r = Box::pin(f).await; r?` or `(|| Box::pin(async { .. }))().await?`, or await
> a bound async block in place. See [Future wrappers](docs/rules/errors-doc.md#future-wrappers) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#29](https://github.com/y-scope/yscope-linter/issues/29) treats a `let` closure whose value is an
> error, such as `let too_large = || Error::TooLarge { max };`, as an error factory that builds that
> error. A run that passed before may fail:
>
> * A call of an error factory in `Err(..)`, `.ok_or(..)` or `.ok_or_else(|| ..)`, or bound with
>   `let` and returned later, as in `let error = too_large(); .. return Err(error);`, returns its
>   error directly. So `return Err(too_large());`, where any head passed, requires
>   ``[`Error::TooLarge`]`` under `## Returned directly`, and `.ok_or_else(|| too_large())?`
>   requires it where a head naming the error type, such as ``[`Error`]``, passed. A factory whose
>   value is a conversion, as in `let too_large = || Outer::from(Error::TooLarge);`, requires the
>   `as` clause that the conversion written in place does. A head that nothing else builds is now
>   reported as stale.
> * A factory named in `.ok_or_else(..)`, as in `x.ok_or_else(too_large)?`, returns its error
>   directly, where it was a `DOC005` opaque site. An `allow(errors-doc-opaque)` that confirmed the
>   site is now reported as unused (`LNT003`), and a `## Forwarded from values` that only the site
>   needed is now reported as unneeded.
> * A `let` closure's parameters hide the earlier bindings of the same names in its body, so
>   `load().map_err(wrap)?` with `let wrap = |e| Error::Wrap(e);` after `let e = Error::A;` maps
>   into `Error::Wrap` alone and requires ``[`load`]'s errors, as [`Error::Wrap`].``, where
>   ``[`load`]'s errors, as [`Error::A`].`` passed.
>
> To migrate: add a head under `Returned directly` for each error that a factory builds, with the
> `as` clause the finding names for a conversion factory, such as
> ``[`Error::TooLarge`], as [`Outer`]``, remove the heads reported as stale and the
> `allow(errors-doc-opaque)` reported as unused, and remove `## Forwarded from values` if nothing
> else needs it. A call under `.map_err(..)` keeps mapping into the factory's error with an `as`
> clause. For a call mapped by a `let` closure whose parameter shares a name with an earlier
> binding, rewrite its `as` clause to the target the finding names. See
> [What builds an error](docs/rules/errors-doc.md#what-builds-an-error) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#34](https://github.com/y-scope/yscope-linter/issues/34) attributes a call's errors to its callee
> only, lets local bindings shadow same-file fns, and takes a variant mapper's `as` target from the
> variant. A run that passed before may fail:
>
> * A fn path or a callable parameter passed by name to a call is no longer a spelling of the call.
>   So `helper(a, b).await?`, `retry(3, grpc_call, is_ok).await` and
>   `cell.get_or_try_init(Self::init).await?` require a bullet for `helper`, `retry` and
>   `OnceCell::get_or_try_init`, and a bullet for the argument, such as ``[`Self::init`]'s errors.``
>   or ``* `grpc_call`'s errors.``, is reported as stale. A closure or an async block passed to a
>   call is still unwrapped, and a spawned task still forwards a fn it runs by name, as in
>   `spawn_blocking(compute)`.
> * A bullet for a callable parameter is kept only when the fn hands the parameter to a spawn fn by
>   name, as in `tracker.spawn(body)`. One that the body only mentions, such as a parameter that it
>   stores or passes to another call, is reported as stale.
> * A parameter or a local binding in effect, such as a `let`, a `for` or `match` arm pattern, or a
>   closure's parameter, shadows a same-file fn of the same name, and a fn of a nested module, such
>   as one in `#[cfg(test)] mod tests`, is out of scope for an unqualified name. So the `event` of
>   `for event in events { planner.plan_event(event)?; }` is no longer a fn of the file, and
>   requires a bullet for `plan_event`, and a shadowed mapper, as in `for wrap in mappers`, is
>   resolved as an unknown one, whose `as` clause takes any target. Of two fns in scope, the one of
>   the innermost module wins.
> * The `as` target of a mapper that builds a tuple variant is the variant, whatever its arguments
>   build. So `.map_err(|_| WireError::Overflow(String::new()))` requires
>   ``as [`WireError::Overflow`]``, where ``as [`String`]`` passed, and
>   `.map_err(|_| Outer::V(Inner::X))` requires ``as [`Outer::V`]``, where ``as [`Inner::X`]``
>   passed. An error returned directly in a variant keeps its inner error as its head.
>
> To migrate: replace a bullet for an argument passed by name with a bullet for the callee, or pass
> a closure that calls the argument to keep documenting its errors; remove the callable-parameter
> bullets reported as stale; and rewrite the `as` clauses to the targets the findings name. See
> [Closures passed to a call](docs/rules/errors-doc.md#closures-passed-to-a-call),
> [Helpers](docs/rules/errors-doc.md#helpers),
> [The `as` clause](docs/rules/errors-doc.md#the-as-clause) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#35](https://github.com/y-scope/yscope-linter/issues/35) reads the declared return types of the
> calls that are the values of closures passed to calls. A run that passed before may fail:
>
> * A call that is the value of a closure or an async block, which the file declares to return
>   something other than a `Result`, is no exit, such as `|| self.hook_context(id)` with
>   `fn hook_context(&self, id: u64) -> HookContext`, `|| make_context(id)`, `|| Self::job(id)` or
>   a call of `build: impl FnOnce() -> HookContext`. So a bullet for it, such as
>   ``[`hook_context`]'s errors.``, is reported as stale, also in a closure that the fn doesn't
>   run, such as the `make_context` of `ids.iter().map(|id| make_context(*id))`, where it was
>   accepted as a nested callee. An `Option<..>`, an `impl Trait`, a type parameter or an alias of
>   the file still counts as a possible `Result`.
> * A closure that declares a return type that isn't a `Result`, such as
>   `|| -> HookContext { HookContext::job(job_id) }`, has no exits, so a bullet for its value call
>   is reported as stale. One that declares an `Option<..>` is unchanged.
> * A statement-level `allow(errors-doc)` written only because such a closure value can't fail, such
>   as the one on `retry_with_backoff(|| self.hook_context(id))`, covers nothing now and is reported
>   as unused (`LNT003`), and the findings of the outer call that it hid are reported once it is
>   removed.
> * The finding for a closure's value call whose return type the rule can't read, in a closure that
>   declares none and doesn't visibly return a `Result`, now reads "can't tell whether `g` can
>   fail: add "* [`g`]'s errors." if it can, or declare the closure's return type, as in
>   `|..| -> T { .. }`, if it can't", in place of "`f` forwards errors from `g`, but ..".
>
> To migrate: remove the bullets and suppressions reported as stale or unused; for a closure whose
> value calls a fn of another crate that can't fail, such as `|| HookContext::job(job_id)` or
> `|channel| { XClient::new(channel) }`, declare the closure's return type, as in
> `|| -> HookContext { HookContext::job(job_id) }`, or pass the fn path, as in
> `ConnectionPool::connect(endpoint, XClient::new)`, in place of an `allow(errors-doc)`. See
> [Closure values](docs/rules/errors-doc.md#closure-values) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#36](https://github.com/y-scope/yscope-linter/issues/36) traces more error sources instead of
> reporting opaque sites. A run that passed before may fail:
>
> * A traced task handle under a timeout, as in `timeout(d, handle).await???` or
>   `timeout(d, tokio::spawn(work())).await???`, returns the join error at the second `?` and
>   forwards what the task runs at the third. So it requires ``[`tokio::task::JoinError`]`` under
>   `## Returned directly` and the task's bullets, such as ``[`work`]'s errors.``, and a bullet for
>   the spawn fn, such as ``[`tokio::spawn`]'s errors.``, is reported as stale.
> * `.context(..)` and `.with_context(..)` are anyhow's adaptors only with exactly one argument. A
>   call with none or several, such as `self.context()?` of a same-file `fn context(&self)`,
>   forwards the method and requires its bullet, and a ``, as [`anyhow::Error`]`` bullet that it
>   needed is reported as stale.
> * A plain block bound with `let` without `mut` runs in place, so a tail call of the block, as in
>   `let r = { load(key) }; r?`, requires its bullet, and a tail `Err(Inner::B)` its head, where the
>   binding was an opaque site.
> * A binding of a value that is always `Ok(..)`, as in `let len = Ok(items.len()); len?`, is no
>   opaque site. An `allow(errors-doc-opaque)` that confirmed it is now reported as unused
>   (`LNT003`), a `## Forwarded from values` that only it needed as unneeded, and a fn left with no
>   error source may have its `# Errors` section reported.
> * A type's constructor fn bound with `let`, as in `let to_error = DecodeError::new;`, is followed
>   as `|e| DecodeError::new(e)` is: `Err(to_error(e))` requires the ``[`DecodeError`]`` head,
>   `.map_err(to_error)` requires the ``as [`DecodeError`]`` clause, and `to_error(e)?` requires
>   ``[`DecodeError::new`]'s errors.``, where each call was reported as unfollowed.
> * An operator expression that `Err(..)` returns without `?`, as in `return Err(total);` after
>   `let total = reserved + usage;` or a tail `Err(-usage)`, builds the fn's error type, so it
>   requires a head that names that type, such as ``[`Usage`]``, where it was an opaque site.
> * The `Ok(r)` of a `match` or an `if let` on a timeout, as in
>   `match timeout(d, async { load().await }).await { Ok(r) => r?, .. }`, and a `let` of a traced
>   task's result, as in `let r = handle.await.expect(..); r`, also under `?`, forward what the
>   future or the task runs, so they require its bullets, where they were opaque sites.
>
> To migrate: add the heads and bullets the findings name; remove the spawn-fn and anyhow bullets
> reported as stale, the `allow(errors-doc-opaque)` comments reported as unused, and the
> `## Forwarded from values` subsections reported as unneeded; and drop workarounds such as a
> closure written only to call a constructor. See
> [What builds an error](docs/rules/errors-doc.md#what-builds-an-error),
> [What forwards](docs/rules/errors-doc.md#what-forwards),
> [Spawned tasks](docs/rules/errors-doc.md#spawned-tasks) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#37](https://github.com/y-scope/yscope-linter/issues/37) matches each call bullet to its call by
> the full paths that the file's `use` items and declared items resolve. A run that passed before
> may fail:
>
> * A bullet must name the fn the code calls, spelled through the file's imports. Under
>   `use spider_core::JobState;` and `use crate::storage;`, `JobState::try_from(raw)` requires
>   ``[`JobState::try_from`]`` or ``[`spider_core::JobState::try_from`]``, and
>   `storage::JobState::try_from(raw)` requires ``[`storage::JobState::try_from`]``. A bullet that
>   names an unrelated path, such as ``[`other::JobState::try_from`]``, or another path to a
>   re-exported item, such as ``[`spider_core::types::JobState::try_from`]``, is reported as stale,
>   and the call as missing.
> * A one-segment bullet such as ``[`load`]`` documents only a free fn `load`, one that the module
>   declares or a `use` item imports, a callable parameter or local binding, or an unresolved
>   one-segment call. It no longer documents `Storage::load(id)`, `Self::load(id)`,
>   `self.load(id)` or `self.store.load(id)`, also when nothing resolves the call, as for
>   `String::from_utf8(bytes)`.
> * `Self::load(id)`, a path through the fn's own type or trait, and `self.load(id)` of a method
>   that the file defines for the fn's own type require ``[`Self::load`]``, or the path of the type
>   or the implemented trait, such as ``[`Store::load`]``. `self.load(id)` of a method that the file
>   doesn't define, and a method call on another receiver, such as `self.store.load(id)` or the
>   last method of a chain, require a qualified bullet, whose qualifier isn't checked.
> * A qualified bullet no longer documents a same-file free fn, so ``[`Cache::load`]`` is stale for
>   `load(id)` of a same-file `fn load`, where ``[`load`]`` or a rooted path such as
>   ``[`crate::cache::load`]`` documents it.
> * A `use .. as ..` rename no longer links two qualifiers of a call in the second pass, since the
>   call's path is resolved through it, so ``[`other::JobState::try_from`]`` doesn't document
>   `CoreState::try_from(raw)` under `use spider_core::JobState as CoreState;`.
> * The message of a missing call names `self.f()` as `Self::f`, and suggests ``[`<type>::f`]``,
>   with the method's type or trait in place of `<type>`, for a method call on another receiver.
>   The message of a stale call bullet suggests the spellings of the same-named calls that no
>   bullet documents, as "; if it documents a call that `f` spells differently, write [`g`]".
>
> Paths that no `use` item or declared item resolves, such as names from a glob import, the prelude,
> a type parameter or an associated type, are matched as before. To migrate: qualify the bullets of
> method calls, write ``[`Self::f`]`` for the fn's own calls, and spell each path call's bullet as
> the file names the call or with the full path that its imports resolve to, as the findings
> suggest. See
> [How calls and errors are matched to bullets](docs/rules/errors-doc.md#how-calls-and-errors-are-matched-to-bullets)
> and [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#38](https://github.com/y-scope/yscope-linter/issues/38) names an error that the fn builds by
> its outermost constructor, and no longer reads its arguments as errors. This supersedes "an error
> returned directly in a variant keeps its inner error as its head" in the note on variant mapper
> targets above. A run that passed before may fail:
>
> * The head of an error built in `Err(..)`, `Err(..)?`, an `Err` arm, `.ok_or(..)`,
>   `.ok_or_else(..)`, an error factory or a builder helper is the variant, constructor call or
>   struct literal written outermost. So `Err(Outer::V(Inner::X))` requires ``[`Outer::V`]``,
>   `Err(A::V(B::W(C::X)))` requires ``[`A::V`]``, and `Err(WireError::Overflow(String::new()))`
>   requires ``[`WireError::Overflow`]``, where ``[`String`], as [`WireError::Overflow`]`` was
>   asked for.
> * A bullet that names an inner value with the variant as its `as` target, such as
>   ``[`Inner::X`], as [`Outer::V`]``, is reported at the bullet, with a message that suggests the
>   outermost constructor. A bare inner head, such as ``[`Inner::X`]``, leaves the variant missing,
>   and is itself reported for removal as data of the variant.
> * An `as` clause on `Returned directly` is only for an explicit conversion, `.into()`,
>   `Into::into`, `From::from`, `Box::new` or anyhow, of the outermost constructor, which isn't
>   followed into its arguments. So `Err(B::W(C::X).into())` in a fn that returns `E` requires
>   ``[`B::W`], as [`E`]``, where ``[`C::X`], as [`B::W`]`` passed.
> * With a `#[from]` conversion of the same file, as in `Err(CacheError::Internal(x).into())`
>   converted into `Error::Cache`, the converted variant ``[`Error::Cache`]`` passes. It was asked
>   for a bogus ``as [`CacheError::Internal`]`` before.
> * A bare `Returned directly` head that names a value inside a mapper's target, such as
>   ``[`Inner::A`]`` beside `.map_err(|_| Outer::V(Inner::A))`, is reported for removal as data of
>   the target, ``[`Outer::V`]``, not as what the call's bullet documents.
>
> To migrate, re-spell each bullet by its outermost constructor, as the findings suggest, and name
> the inner value in the free text after the head if it helps. See
> [What builds an error](docs/rules/errors-doc.md#what-builds-an-error),
> [Conversions](docs/rules/errors-doc.md#conversions) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#39](https://github.com/y-scope/yscope-linter/issues/39) documents each callee with one bullet,
> and takes no `as` clause in an `anyhow` fn. This supersedes "each mapping of a call needs its own
> bullet" in the note on the section format above, and the ``as [`anyhow::Error`]`` that an
> explicit conversion needed in an `anyhow` fn, and it resolves item 1 of
> [#33](https://github.com/y-scope/yscope-linter/issues/33). A run that passed before may fail:
>
> * A callee takes one bullet under `## Forwarded from calls`. A second bullet for it, spelled the
>   same or another way that the file's `use` items resolve to the same path, is reported for
>   removal whatever its `as` clause: ``[`load`]'s errors.`` beside
>   ``[`load`]'s errors, as [`Error::Db`].``, or ``[`store::load`]'s errors.`` beside
>   ``[`load`]'s errors.`` under `use store::load;`.
> * When a callee's errors leave the fn in more than one way, unmapped and mapped, or mapped into
>   different errors, its bullet takes no `as` clause. So `load().map_err(Error::Io)?` beside
>   `load().map_err(Error::Db)?` requires ``[`load`]'s errors.``, where
>   ``[`load`]'s errors, as [`Error::Io`].`` and ``[`load`]'s errors, as [`Error::Db`].`` passed,
>   and ``[`load`]'s errors, as [`Error::Io`] or [`Error::Db`].`` is reported. Free text after the
>   bullet may describe the mappings. A callee mapped one way keeps its `as` clause.
> * In an `anyhow` fn, no bullet takes an `as` clause, under `## Returned directly` or
>   `## Forwarded from calls`, whatever the conversion: `?`, `.into()`, `Into::into`, `From::from`,
>   `anyhow::Error::from`, `.context(..)`, or a mapping into another type first, such as
>   `.map_err(Error::Io)?`. So ``[`encode`]'s errors, as [`anyhow::Error`].`` becomes
>   ``[`encode`]'s errors.``, and ``[`Error::Bad`], as [`anyhow::Error`], if ..`` becomes
>   ``[`Error::Bad`] if ..``. An `as` clause there is reported, with the bullet without it, also in
>   the contract of a trait method declaration that returns `anyhow::Result`.
>
> To migrate, merge each callee's bullets into one and drop every `as` clause in an `anyhow` fn, as
> the findings suggest. See [The `as` clause](docs/rules/errors-doc.md#the-as-clause),
> [`anyhow` fns](docs/rules/errors-doc.md#anyhow-fns) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#40](https://github.com/y-scope/yscope-linter/issues/40) reads a constructor closure value as a
> value, binds the name of a `match` arm to the matched call, and reports an `# Errors` section on a
> fn that can't fail. A run that passed before may fail:
>
> * A closure whose value calls a variant or a tuple struct, such as `|| Error::NotFound(id)`, is no
>   exit, like a variant path or a struct literal, so an `allow(errors-doc)` that covered its
>   "can't tell whether `Error::NotFound` can fail" finding is reported as unused. A constructor fn
>   such as `Type::new(..)` stays a call.
> * The name of a `match` arm that binds the whole matched call, such as `result` of
>   `result => result.map_err(Failure::Local)?`, is bound to the call like a `let` binding of it, so
>   each use forwards the call with the adaptor at the use. So that arm requires
>   ``[`write`]'s errors, as [`Failure::Local`].`` for `match write() { .. }`, where
>   ``[`Failure::Local`] if ..`` under `Returned directly` passed, and an `allow(errors-doc-opaque)`
>   on a use such as `result => { result?; }` or `result => return result` is reported as unused.
> * A fn that returns nothing, `()`, `!`, or an `impl Future` of one of these, such as an
>   `async fn` without a return type, can't fail, so its `# Errors` section is reported:
>   "`fail` returns nothing, so it can't fail; remove its `# Errors` section".
>
> To migrate, remove the unused suppressions and the sections of fns that can't fail, and replace a
> mapper target's head with the call's bullet, as the findings suggest. See
> [Closure values](docs/rules/errors-doc.md#closure-values),
> [What forwards](docs/rules/errors-doc.md#what-forwards),
> [Which fns are checked](docs/rules/errors-doc.md#which-fns-are-checked) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#41](https://github.com/y-scope/yscope-linter/issues/41) takes an `as` clause only for a mapping
> with one target, and forwards the call of every `.context(..)` in an `anyhow` fn. This supersedes
> "A callee mapped one way keeps its `as` clause" in the #39 note above for a mapping with more than
> one target. A run that passed before may fail:
>
> * A mapping's targets are every value it can produce: the tail and the `return` values of a
>   closure, a `let` closure or a mapper fn, the branches of an `if` or a `match`, and, as one
>   target together, the branches that convert the error, pass it on or call a mapper the rule can't
>   resolve. A mapping with more than one target takes no `as` clause, so
>   ``[`load`]'s errors, as [`Error::Other`].`` is reported for
>   `load().map_err(|err| { if is_missing(&err) { return Error::NotFound; } Error::Other })`, and so
>   is ``as [`Error::NotFound`]`` for `|err| if c { Error::NotFound } else { err.into() }`. The same
>   holds for a helper given an `Err(e)` binding and for a mapped join error under
>   `## Returned directly`. An `as` clause that lists more than one link, such as
>   ``as [`Error::A`] or [`Error::B`]``, is reported whatever the mapping, also for a conversion, an
>   unresolved mapper and a trait method declaration's contract.
> * In an `anyhow` fn, `.context(..)` and `.with_context(..)` on a call forward the call, whatever
>   it returns, so the call requires its bullet under `## Forwarded from calls`, where an
>   ``[`anyhow::Error`] if ..`` head under `## Returned directly` passed. The head documents only
>   the errors that the fn builds with `bail!`, `ensure!` or `anyhow!`. A call that returns an
>   `Option`, such as `std::env::var_os(..)`, requires its bullet too, which stands for the `None`
>   case, and the missing finding no longer suggests the head for it.
>
> To migrate, drop the `as` clauses that the findings report and name the targets in the free text,
> as in ``[`load`]'s errors, mapped into [`Error::NotFound`] when it is missing.``, and add a
> bullet for each call under a context in an `anyhow` fn, removing a head left over for it by hand.
> See [The `as` clause](docs/rules/errors-doc.md#the-as-clause),
> [Contexts and `anyhow` fns](docs/rules/errors-doc.md#contexts-and-anyhow-fns) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> [#42](https://github.com/y-scope/yscope-linter/issues/42) names the builder of an error whose body
> the rule can't read with a `returned from` clause. This supersedes "any head under `Returned
> directly` documents it" for a helper of another file and for a callable parameter. A run that
> passed before may fail:
>
> * An error that a callable parameter, or a fn or an associated fn that the file doesn't declare,
>   builds in `Err(..)`, `.ok_or(..)`, `.ok_or_else(f)`, `.ok_or_else(|| f(..))`, an `Err` arm or a
>   `let` binding returned later requires ``[`T`] returned from `not_found` if ..`` for a parameter,
>   or ``[`T`] returned from [`errors::not_found`] if ..`` for a fn, linked as a call bullet is. `T`
>   is the fn's error type, or one of its variants, where the error leaves the fn without a
>   conversion, the parameter's declared output type under a `?` or a conversion, and isn't checked
>   for a fn there. An explicit conversion adds ``, as [`E`]`` after the clause. So
>   ``[`ExecutorError`] if ..`` for `Err(ExecutorError::incompatible_version(..))` of a type of
>   another file, ``[`Status`] if ..`` for `Err(Status::internal(..))`, and ``[`Error`] if ..`` for
>   `Err(not_found())` are reported with the bullet to write, and a head that named another type,
>   such as ``[`Other::Mongo`]`` for `not_found`, is stale beside the missing bullet.
> * The file's `From` conversions no longer respell such an error: ``[`Error::Db`]`` for
>   `Err(DbError::corrupted(1).into())` becomes
>   ``[`DbError`] returned from [`DbError::corrupted`], as [`Error`]``.
> * `.ok_or_else(f)` and `.ok_or_else(&f)` of a callable parameter or a fn of another file are no
>   longer `errors-doc-opaque` sites: their error needs the bullet above, and an
>   `allow(errors-doc-opaque)` on them is reported as unused (`LNT003`).
> * `returned from` right after a head is reserved: free text such as
>   ``[`Error::Empty`] returned from the cache`` is reported as a clause without a callable.
> * A same-file fn, a `let` closure, a method such as `reader.corrupt(..)` and a `let f = T::ctor;`
>   binding keep naming the error they build, or its type, and a `returned from` clause for one of
>   them, or for a callable that builds no error the fn returns, is reported as stale.
>
> To migrate, re-spell each bullet as the findings suggest, and remove the suppressions reported as
> unused. See [Builders the rule can't
> read](docs/rules/errors-doc.md#builders-the-rule-cant-read) and
> [Migrating](docs/rules/errors-doc.md#migrating).

> [!IMPORTANT]
> `errors-doc-opaque` (`DOC005`) is new and runs by default, and `errors-doc` names more sources
> with it. A run that passed before may fail:
>
> * Each opaque site of a fn with a `# Errors` section, such as `res?` on a variable,
>   `handle.await?`, `Err(e)` of a value or a returned `handle.await.map_err(Error::Join)?`, is a
>   `DOC005` finding at every depth of the body, closures included, until a statement-level `allow`
>   confirms it.
> * Where `errors-doc-opaque` runs, outside test code that it skips, every other suppression form
>   that names it is an `invalid-suppression`: an `allow` in a fn's header, `allow-item`,
>   `allow-start`, `allow-end` and `allow-file`. A set prefix, such as `allow(DOC)` or
>   `allow-file(DOC)`, no longer names it, is an `invalid-suppression` for it too, and still covers
>   the set's other rules.
> * `errors-doc` now names the source of forwarding shapes that it treated as opaque before, so a fn
>   that forwards a call through one of them may get a new finding that asks for a bullet:
>   * `match` and `if let` arms on a call: catch-all and guarded forwarding arms, such as `r => r`
>     while no earlier arm such as `Err(_)` takes every error, and `Err(e) if c => Err(e)`;
>     `Err(e @ ..)`, `Err(e.clone())`, `Err(e)?`, `Err(e.context(..))` and
>     `Err(e).with_context(..)` in a forwarding arm; an arm's `Err(e)` passed on from a nested `if`
>     or `else` branch or an inner `match` arm, such as
>     `Err(e) => if eof { Err(e) } else { Ok(0) }`; and forwarding arms on a reference to a call,
>     such as `if let Err(e) = &load()`.
>   * `let` bindings: a `let`-`else` on a call and a `let` of a `match` that keeps a call's error or
>     `Result`; `let e = helper(..)`; a typed or aliased binding of a call other than a sink such
>     as `.collect()`, and `.clone()` of one; a `let` inside a block whose value is the binding and
>     leaves the fn at a `?` or a `return`, such as `{ let r = load(); r }?`; and `let` bindings of
>     in-place closures and awaited async blocks whose value leaves the fn other than through
>     `.map_err(..)`.
>   * Closures: the error parameter of `.or_else(|e| ..)` and `.map_or_else(|e| .., ..)`, and `Err`
>     in its place, as in `.or_else(Err)`; and a call of a `let` closure whose value builds an
>     error, such as `internal(..)` after `let internal = |r| Err(Error::Internal { r })`, which
>     asks for a variant bullet.
>   * In-place scopes and macros: async blocks awaited in place or passed to `try_join!`, and the
>     arm bodies of a `select!` that now parse.
>   * Calls and helpers: `fut.await?` on a callable parameter; a method of `self` that the file
>     defines, also with a value method's name; an awaited `.collect()`; a helper method on a
>     variable, parameter or field of `self`, such as `Err(reader.corrupt(..))`; and a helper fn
>     that can't be resolved, such as `crate::error::builder(..)` in another file, in
>     `.ok_or(helper(..))` or `.ok_or_else(|| helper(..))`, which asks for a bullet for the error
>     it builds; and a conversion of an `Err(..)` value, such as
>     `Err(Error::Variant).map_err(Into::into)?`, which returns the variant.
> * Where such a shape was a fn's only opaque site, the fn's bullets lose the relaxation that the
>   opaque site gave them, so a bullet that it kept may now be stale. So may a
>   `Forwarded from calls` bullet beside a `#` interpolation in `quote!`, which is no longer an
>   opaque site, and a variant bullet beside a literal or message error such as `Err(())` or
>   `.ok_or_else(|| 0)`, which needs no bullet.
> * `Err(e).map_err(f)` in a forwarding arm, such as `Err(e) => Err(e).map_err(Error::Wrap)` in a
>   `match load()`, maps `load`'s error as `load().map_err(Error::Wrap)` does, instead of returning
>   `Error::Wrap` directly, and a bullet for `load` with ``as [`Error::Wrap`]`` documents it.
> * A pattern binding, such as the `r` of `for r in rx`, or a closure parameter, such as the `r` of
>   `|r| { r?; .. }`, hides an outer `let r = load();`, so a `?` on it is an opaque site instead of
>   a forward of `load`, and a bullet for `load` that only it kept may now be stale.
>
> To migrate, confirm each site with `// yscope-linter: allow(errors-doc-opaque): <reason>` above
> its statement or at the end of the line of the site, or name its source, such as with
> `.map_err(Error::Variant)?`; add the bullets that `errors-doc` now asks for, remove the
> bullets it now reports as stale, and name the other rules of a set prefix explicitly. See
> [`errors-doc-opaque`](docs/rules/errors-doc-opaque.md#migrating). The errors of confirmed sites
> are documented under `## Forwarded from values`, which phase B of
> [y-scope/yscope-linter#23](https://github.com/y-scope/yscope-linter/issues/23) requires, as the
> note above describes.

The design and the internals are in [`docs/design.md`](docs/design.md).

## Install

```text
cargo install --locked --git https://github.com/y-scope/yscope-linter yscope-linter
```

This installs two binaries:

* `yscope-linter`, which lints the files and directories it is given. See [Usage](#usage).
* `cargo-yscope-linter`, which cargo runs for `cargo yscope-linter` to lint the packages of a cargo
  workspace. See [Cargo integration](#cargo-integration).

## Usage

```text
yscope-linter [OPTIONS] [TARGET]...
```

| Argument                 | Meaning                                                                                  |
| ------------------------ | ---------------------------------------------------------------------------------------- |
| `TARGET`                 | A file, a directory, or `FILE:RANGES` (for example `src/a.rs:10-20,30,40-45`).           |
| `--rule <ID>`            | Enable only this rule, code (`DOC003`) or set (`DOC`). Repeatable. Default: every rule.  |
| `--width <N>`            | The fill width for `comment-greedy-wrap`. Default: 100.                                  |
| `--skip-tests`           | Skip test code in every rule. Default: each rule's own, and every rule checks test code. |
| `--skip-tests=<ID>,...`  | Skip test code in the listed rules, codes or sets only. The others keep their defaults.  |
| `--no-skip-tests`        | Check test code in every rule, overriding a `skip-tests` setting.                        |
| `--exclude <PATH>`       | Skip this file or directory, matched as a path prefix by whole components. Repeatable.   |
| `--diff <FILE>`          | Lint only the lines changed by a unified diff. `-` reads the diff from stdin.            |
| `--format <FORMAT>`      | `text` (default) or `github` (GitHub Actions `::error` workflow commands).               |

* Directories are walked recursively for `.rs` files, skipping `target/` and hidden directories.
* A file named explicitly is always checked.
* `--rule` matches case-sensitively: names are lowercase, and codes and sets uppercase. A set names
  every rule of the set that isn't deprecated. A deprecated rule named by name or code is skipped
  with a warning on stderr. See [Selecting rules by name, code or
  set](docs/rules/README.md#selecting-rules-by-name-code-or-set).
* A file with a plain `//` comment holding the word `@generated` in its first five lines is skipped.
  The summary on stderr counts it separately.
* Test code is a fn with an attribute whose last path segment is `test`, such as `#[test]` or
  `#[tokio::test]`, an item marked `#[cfg(test)]` with everything inside it, and a module file whose
  parent declares it with `#[cfg(test)] mod tests;`.
* `comment-greedy-wrap` checks every comment and has no notion of test code, so skipping test code
  doesn't change it. Naming it by its name or code in a `--skip-tests` list has no effect and prints
  a warning on stderr. A set such as `DOC` doesn't name it.
* The list of `--skip-tests` is comma-separated and takes what `--rule` takes, including the warning
  for a deprecated rule. It must follow `=`: `--skip-tests ORG001` skips test code in every rule and
  lints a `TARGET` named `ORG001`.
* Of `--skip-tests`, `--skip-tests=<ID>,...` and `--no-skip-tests`, the last one given wins. A later
  list replaces an earlier one.
* `--include-tests` is deprecated and has no effect, since test code is checked by default. It
  prints a warning on stderr.

> [!IMPORTANT]
> Test code is checked by default. Before, `errors-doc`, `symbol-order`, `trait-params-doc` and
> `type-params-doc` skipped it unless `--include-tests` was given. To keep the old output, pass
> `--skip-tests`, or set `skip-tests = true` in the [`Cargo.toml` settings](#settings).

Each diagnostic is one line on stdout, sorted by path, line and column:

```text
<path>:<line>:<column>: <code> <name>: <message>
```

> [!IMPORTANT]
> The code is new, so a parser of the old output needs updating. The old and new shapes are:
>
> ```text
> <path>:<line>:<column>: <name>: <message>
> <path>:<line>:<column>: <code> <name>: <message>
> ```
>
> The GitHub annotation title changes from `<name>` to `<code> <name>` in the same way.

For example:

```text
src/cache.rs:12:1: DOC003 type-params-doc: struct `Cache` has generic parameters but no `# Type Parameters` section; add one with a bullet for each of `Value`
```

With `--format github`, the title of each annotation is `<code> <name>` too.

Besides the rules, these meta codes are always on and can't be selected or suppressed:

* `LNT001 parse-error`: a file that can't be lexed, or that `syn` can't parse.
* `LNT002 invalid-suppression`: a malformed or misplaced suppression comment.
* `LNT003 unused-suppression`: a suppression comment that covered no finding, or that names a
  deprecated rule.

Exit codes:

* `0`: no diagnostics.
* `1`: at least one diagnostic.
* `2`: a usage error, an invalid target or diff, or an I/O failure. Nothing is printed to stdout.

`yscope-linter` doesn't read `Cargo.toml`, so the settings of
[Cargo integration](#cargo-integration) don't apply to it.

## Cargo integration

```text
cargo yscope-linter [OPTIONS]
```

`cargo yscope-linter` lints the packages of a cargo workspace. It finds them with `cargo metadata`,
so it lints the workspace members' files and nothing else in the repository, and it reads its
settings from their `Cargo.toml` files.

It takes the options of `yscope-linter`, which keep their meaning, and cargo's package selection
options, but no `TARGET`:

| Argument                   | Meaning                                                                     |
| -------------------------- | --------------------------------------------------------------------------- |
| `--manifest-path <PATH>`   | The `Cargo.toml` of the workspace or package. Default: found as cargo does. |
| `-p`, `--package <NAME>`   | Lint only this workspace member. Repeatable.                                |
| `--workspace`              | Lint every workspace member. It takes precedence over `-p`, as in cargo.    |
| `--exclude-package <NAME>` | With `--workspace`, skip this member. Repeatable.                           |

* Without `-p` or `--workspace`, the packages are the ones cargo selects for the manifest:
  * The manifest's package, if the manifest isn't the workspace root.
  * Else the workspace's `default-members`, if it sets them.
  * Else the root package, or every member of a virtual workspace.
* `--exclude-package` is named so to keep `--exclude <PATH>` for paths. Unlike cargo, which only
  warns, an unknown name in `-p` or `--exclude-package` is an error.
* Each selected package's directory is walked for `.rs` files as a directory `TARGET` is, so all its
  targets are linted: the library, binaries, tests, examples, benches and the build script. The walk
  also skips the workspace's target directory, and the directories with their own `Cargo.toml`,
  which hold other packages. A nested workspace member is linted once, as its own package, if it is
  selected.
* `--exclude <PATH>` and the paths of the diagnostics are relative to the current directory.
* With `--diff`, only the changed files of the selected packages are linted.
* A `TARGET` is a usage error. To lint some files only, run `yscope-linter` on them, or use
  `--diff`.

### Settings

A workspace and each package can set defaults for the options in their `Cargo.toml`:

```toml
[workspace.metadata.yscope-linter]
width = 100
skip-tests = ["symbol-order"]
exclude = ["components/proto/src/generated"]
rules = ["DOC", "symbol-order"]

[package.metadata.yscope-linter]
width = 80
```

| Key           | Type                         | Meaning                                                                                                   |
| ------------- | ---------------------------- | --------------------------------------------------------------------------------------------------------- |
| `width`       | positive integer             | As `--width`.                                                                                             |
| `skip-tests`  | boolean or array of rule IDs | As `--skip-tests` if `true`, as `--no-skip-tests` if `false`, and as `--skip-tests=<ID>,...` if an array. |
| `exclude`     | array of paths               | As `--exclude`, with paths relative to the directory of the `Cargo.toml` that sets it.                    |
| `rules`       | array of rule IDs            | As `--rule`: names, codes or sets. An empty array enables no rule.                                        |

* The `[workspace.metadata.yscope-linter]` table is read from the workspace root's `Cargo.toml`. A
  package's `[package.metadata.yscope-linter]` table applies to that package's files only.
* Each option comes from the first of the command line, the package's table and the workspace's
  table that sets it, and else from the default. `--skip-tests` and `--no-skip-tests` set
  `skip-tests` either way, so the command line overrides a table in both directions.
* A `skip-tests` or `rules` array replaces the value it overrides instead of adding to it. A package
  that skips test code in one more rule than the workspace repeats the workspace's list. Without any
  `skip-tests`, each rule uses its own default, and an empty array does the same.
* Excludes add up: the command line's, the package's and the workspace's all apply.
* An unknown key, a value of the wrong type, and an unknown rule in `rules` or `skip-tests` are
  errors that name the table and its `Cargo.toml`. A deprecated rule in either is ignored with a
  warning on stderr, and so is `comment-greedy-wrap` when `skip-tests` names it by its name or code.
  The other keys of `[workspace.metadata]` and `[package.metadata]` belong to other tools and are
  ignored.

### Errors

These are fatal errors, with exit code `2` and nothing printed to stdout:

* Cargo can't be run. The subcommand runs the cargo that `$CARGO` names, as cargo sets it, or else
  `cargo`.
* `cargo metadata` fails. Its own error is printed to stderr first.
* An invalid setting, or an unknown package name.

## Using it in CI

To lint only the lines a branch changes, pipe a zero-context diff into `--diff -` from the
repository root:

```text
git diff -U0 origin/main -- '*.rs' | yscope-linter --diff -
```

On GitHub Actions, `--format github` turns each diagnostic into an annotation on the pull request:

```text
git diff -U0 origin/main -- '*.rs' | yscope-linter --diff - --format github
```

To lint only the changed lines of a cargo workspace's packages, with their `Cargo.toml` settings:

```text
git diff -U0 origin/main -- '*.rs' | cargo yscope-linter --workspace --diff - --format github
```

* The diff's `+++` paths must have the `b/` prefix. If your Git config changes the prefixes, add
  `--no-ext-diff --src-prefix=a/ --dst-prefix=b/` to the `git diff` command.
* A diff with context lines (without `-U0`) is accepted too, but its context lines are linted as if
  they had changed.
* A finding is reported when it touches a changed line. For `errors-doc` and `errors-doc-opaque`,
  that is any line of the fn, so deleting a bullet reports the forward it documented, and deleting
  the confirmation of an opaque site reports the site.
* Suppressions apply before the line filter. See [Suppressions with `--diff` and
  `FILE:RANGES`](docs/suppression.md#suppressions-with---diff-and-fileranges).
