//! The library APIs whose errors `errors-doc` knows how to attribute. Every table but
//! [`FUTURE_WRAPPER_FNS`] is matched by the last segment of a fn path, a macro path or by a method
//! name only, so a same-named fn of any type is treated the same way.

/// Methods whose receiver's error passes through unchanged. A member forwards its receiver's
/// callee, so `foo().map(..)?` forwards `foo`.
pub const PASS_THROUGH_METHODS: [&str; 3] = ["map", "inspect", "inspect_err"];

/// Methods that gather the results of their receiver's items. A member's errors are the errors of
/// the callable that produces the items, as [`ITEM_PRODUCING_METHODS`] and [`ITEM_KEEPING_METHODS`]
/// find it.
pub const SINK_METHODS: [&str; 6] = [
    "collect",
    "try_collect",
    "sum",
    "product",
    "transpose",
    "flatten",
];

/// Methods that may return a value taken out of their receiver, such as `.expect(..)` or
/// `.clone()`. A `Result` that a member returns comes from the receiver's value, which the scan
/// can't attribute.
pub const RECEIVER_VALUE_METHODS: [&str; 8] = [
    "expect",
    "unwrap",
    "unwrap_or",
    "unwrap_or_else",
    "unwrap_or_default",
    "clone",
    "cloned",
    "copied",
];

/// Methods that may return one of their arguments or the value of a closure argument, such as
/// `.map_or(Err(..), |_| Ok(()))`. A member's errors are the errors of those arguments.
pub const ARGUMENT_VALUE_METHODS: [&str; 4] =
    ["map_or", "map_or_else", "unwrap_or", "unwrap_or_else"];

/// Fns that gather the results of the futures their argument yields. A member's errors are the
/// errors of the callable that produces the futures.
pub const SINK_FNS: [&str; 2] = ["try_join_all", "join_all"];

/// Iterator and stream adaptors whose callable produces the items, such as `.map(f)`. A member's
/// callable is classified as the source of the items' errors.
pub const ITEM_PRODUCING_METHODS: [&str; 4] = ["map", "flat_map", "then", "and_then"];

/// Iterator and stream adaptors that keep their receiver's items, such as `.filter(..)`. The scan
/// looks through a member to the adaptor that produces the items.
pub const ITEM_KEEPING_METHODS: [&str; 13] = [
    "filter",
    "skip",
    "take",
    "rev",
    "fuse",
    "peekable",
    "inspect",
    "skip_while",
    "take_while",
    "step_by",
    "buffered",
    "buffer_unordered",
    "boxed",
];

/// Iterator, stream and `Result` methods whose closures receive the items or the value of their
/// receiver, such as `.map(|item| ..)`. Messages call the values of such a closure's parameters
/// items of the receiver.
pub const ITEM_METHODS: [&str; 22] = [
    "map",
    "flat_map",
    "then",
    "and_then",
    "filter",
    "filter_map",
    "find_map",
    "map_while",
    "scan",
    "for_each",
    "for_each_concurrent",
    "try_for_each",
    "try_for_each_concurrent",
    "fold",
    "try_fold",
    "any",
    "all",
    "find",
    "position",
    "inspect",
    "skip_while",
    "take_while",
];

/// Iterator methods whose closure returns an `Option`, such as `.filter_map(..)`. A `?` in such a
/// closure is no error site.
pub const OPTION_CLOSURE_METHODS: [&str; 4] = ["filter_map", "find_map", "map_while", "scan"];

/// The query builder fns of `sqlx`, with the type of the builder each one returns. A method called
/// on a member's builder is qualified by that type, such as `QueryAs::fetch_one`.
pub const BUILDER_FNS: [(&str, &str); 6] = [
    ("query", "Query"),
    ("query_as", "QueryAs"),
    ("query_scalar", "QueryScalar"),
    ("query_with", "Query"),
    ("query_as_with", "QueryAs"),
    ("query_scalar_with", "QueryScalar"),
];

/// The query builder methods that return the builder they are called on. A member keeps the type of
/// its receiver's builder.
pub const BUILDER_KEEPING_METHODS: [&str; 2] = ["bind", "persistent"];

/// Fns and methods that spawn a task, whose awaited or joined handle fails with a join error. A
/// call of a member with one argument is traced to the `.await` or `.join()` of its handle, which
/// gives the join error a fixed head and forwards what the task runs. A call with more arguments
/// isn't traced, so the join error and the task's own error are opaque sites.
pub const SPAWN_FNS: [&str; 2] = ["spawn", "spawn_blocking"];

/// Fns and methods that run a closure or a future passed to them elsewhere, such as on another
/// thread, and are never traced. A closure passed to a member isn't part of the fn.
pub const RUN_ELSEWHERE_FNS: [&str; 3] = ["spawn_scoped", "spawn_local", "spawn_on"];

/// Fns and methods whose closure or async block argument is classified by a rule of its own, such
/// as `timeout(d, f)??`, so it isn't part of the fn as a closure passed to a call.
pub const OWN_RULE_FNS: [&str; 3] = ["timeout", "timeout_at", "block_on"];

/// Methods whose closure arguments see the receiver's value, items or error, such as `.or_else(..)`
/// or `.retain(..)`, or which receive an `Ok` value, such as `.map_ok(..)`, other than the item
/// methods and error adaptors that the scan knows by other tables. A closure passed to a member
/// isn't part of the fn as a closure passed to a call.
pub const CLOSURE_ADAPTOR_METHODS: [&str; 10] = [
    "or_else",
    "ok_or_else",
    "map_ok",
    "inspect_ok",
    "map_ok_or_else",
    "try_filter",
    "try_filter_map",
    "try_take_while",
    "try_skip_while",
    "retain",
];

/// Methods that wrap a future into one with the same output, such as `.instrument(span)` or
/// `.boxed()`. A same-named method may not be a future wrapper, so a call of a member with at most
/// one argument is the future its receiver is only where its value is a future that the fn runs,
/// such as an awaited one, and is a call of the method elsewhere. A call of a member on `self`,
/// such as `self.instrument(job)`, is always a call of the fn's own method.
pub const FUTURE_WRAPPER_METHODS: [&str; 6] = [
    "instrument",
    "in_current_span",
    "with_subscriber",
    "with_current_subscriber",
    "boxed",
    "boxed_local",
];

/// Fns that wrap a future into one with the same output, such as `Box::pin(f)`, each as the last
/// two segments of its path. A call of a member with exactly one argument is the future its
/// argument is, wherever the scan awaits, binds, matches, spawns or passes it.
pub const FUTURE_WRAPPER_FNS: [(&str, &str); 2] = [("Box", "pin"), ("Box", "new")];

/// Macros that pin a future in place, such as `std::pin::pin!(f)`, by the last segment of the
/// macro's path. A member's value is the future its only argument is, as for
/// [`FUTURE_WRAPPER_FNS`]. `tokio::pin!(f)` is a statement that pins `f` under its own name, so it
/// is never a value.
pub const FUTURE_WRAPPER_MACROS: [&str; 1] = ["pin"];

/// The head of the join error of an awaited tokio task, as [`SPAWN_FNS`] traces it.
pub const JOIN_ERROR_HEAD: &str = "tokio::task::JoinError";

/// The head of the panic of a joined thread, as [`SPAWN_FNS`] traces it: the `std::thread::Result`
/// that `.join()` returns, since the panic payload can't be linked.
pub const THREAD_PANIC_HEAD: &str = "std::thread::Result";

/// Fns that run their only argument, a closure, before they return, and return its value, such as
/// `std::thread::scope(|scope| ..)`. A member's closure is part of the fn when the call's value
/// leaves the fn.
pub const IN_PLACE_FNS: [&str; 2] = ["scope", "block_in_place"];

/// The traits whose implementors a fn may call or await to get a result. A parameter bounded by a
/// member is a callable parameter.
pub const CALLABLE_TRAITS: [&str; 8] = [
    "Fn",
    "FnMut",
    "FnOnce",
    "AsyncFn",
    "AsyncFnMut",
    "AsyncFnOnce",
    "Future",
    "IntoFuture",
];
