//! Rendering short expressions as code for diagnostic messages, with call arguments elided.

use quote::ToTokens;

/// Renders `expr` as code for a message. Call and macro arguments and indices are elided as `..`,
/// and generic arguments are dropped, so `collection.find(filter).with_options(options)` renders as
/// `collection.find(..).with_options(..)`.
///
/// # Returns
///
/// The rendering, or [`None`] if `expr` holds something other than paths, fields, method calls,
/// calls, `.await`, `?`, parentheses, references, dereferences, macros and indexing, or if its
/// rendering is longer than [`MAX_LEN`] characters.
pub fn render(expr: &syn::Expr) -> Option<String> {
    let text = render_unbounded(expr)?;
    (text.chars().count() <= MAX_LEN).then_some(text)
}

/// Renders `expr` as [`render`] does, or, if that fails for a method call, as the root of its
/// method chain and the end of the chain after an elision, such as
/// `sqlx::query(..)...await.context(..)?.with_context(..)`. The end holds as many of the chain's
/// last method calls, `.await` and `?` as fit in [`MAX_LEN`] characters, and at least its last
/// method call.
///
/// # Returns
///
/// The rendering, or [`None`] if neither form applies: `expr` isn't a method call, or the chain's
/// root doesn't render or doesn't fit beside its last method call.
pub fn render_or_last_method(expr: &syn::Expr) -> Option<String> {
    if let Some(text) = render(expr) {
        return Some(text);
    }
    let syn::Expr::MethodCall(_) = expr else {
        return None;
    };
    let mut links = Vec::new();
    let mut root = expr;
    loop {
        root = match root {
            syn::Expr::MethodCall(method_call) => {
                links.push(format!(
                    ".{}({})",
                    method_call.method,
                    elided_args(method_call.args.is_empty())
                ));
                &method_call.receiver
            }
            syn::Expr::Await(expr_await) => {
                links.push(".await".to_owned());
                &expr_await.base
            }
            syn::Expr::Try(expr_try) => {
                links.push("?".to_owned());
                &expr_try.expr
            }
            _ => break,
        };
    }
    let head = render_unbounded(root)
        .filter(|head| head.chars().count() + ELISION.len() + links[0].len() <= MAX_LEN)?;
    let mut end = links[0].clone();
    let mut kept_end = end.clone();
    for link in &links[1..] {
        end = format!("{link}{end}");
        if head.chars().count() + ELISION.len() + end.chars().count() > MAX_LEN {
            break;
        }
        if end.starts_with('.') {
            kept_end.clone_from(&end);
        }
    }
    Some(format!("{head}{ELISION}{kept_end}"))
}

/// # Returns
///
/// The segments of `path` joined with `::`, without their generic arguments.
pub fn path_text(path: &syn::Path) -> String {
    let segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.to_token_stream().to_string())
        .collect();
    let leading = if path.leading_colon.is_some() {
        "::"
    } else {
        ""
    };
    format!("{leading}{}", segments.join("::"))
}

/// # Returns
///
/// `expr_path` as code, with its qualified self type and generic arguments, such as
/// `<T as Load>::load` or `str::parse::<u32>`.
pub fn expr_path_text(expr_path: &syn::ExprPath) -> String {
    let mut text = expr_path.to_token_stream().to_string();
    for (spaced, tight) in [
        (" :: ", "::"),
        (":: ", "::"),
        (" ::", "::"),
        (" <", "<"),
        ("< ", "<"),
        (" >", ">"),
        (" ,", ","),
        ("& ", "&"),
        (" (", "("),
    ] {
        text = text.replace(spaced, tight);
    }
    text
}

/// The longest rendering that [`render`] returns, in characters.
const MAX_LEN: usize = 60;

/// The text that stands for the elided part of a method chain. The `.` of the link after it
/// follows, so the elision reads `...`.
const ELISION: &str = "..";

/// # Returns
///
/// `expr` rendered as [`render`] describes, without a length limit.
fn render_unbounded(expr: &syn::Expr) -> Option<String> {
    let text = match expr {
        syn::Expr::Path(expr_path) if expr_path.qself.is_none() => path_text(&expr_path.path),
        syn::Expr::Field(expr_field) => {
            let member = match &expr_field.member {
                syn::Member::Named(ident) => ident.to_string(),
                syn::Member::Unnamed(index) => index.index.to_string(),
            };
            format!("{}.{member}", render_unbounded(&expr_field.base)?)
        }
        syn::Expr::MethodCall(method_call) => format!(
            "{}.{}({})",
            render_unbounded(&method_call.receiver)?,
            method_call.method,
            elided_args(method_call.args.is_empty())
        ),
        syn::Expr::Call(call) => format!(
            "{}({})",
            render_unbounded(&call.func)?,
            elided_args(call.args.is_empty())
        ),
        syn::Expr::Await(expr_await) => format!("{}.await", render_unbounded(&expr_await.base)?),
        syn::Expr::Try(expr_try) => format!("{}?", render_unbounded(&expr_try.expr)?),
        syn::Expr::Paren(expr_paren) => format!("({})", render_unbounded(&expr_paren.expr)?),
        syn::Expr::Group(expr_group) => render_unbounded(&expr_group.expr)?,
        syn::Expr::Reference(expr_reference) => {
            let mutability = if expr_reference.mutability.is_some() {
                "mut "
            } else {
                ""
            };
            format!("&{mutability}{}", render_unbounded(&expr_reference.expr)?)
        }
        syn::Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Deref(_),
            expr,
            ..
        }) => format!("*{}", render_unbounded(expr)?),
        syn::Expr::Macro(expr_macro) => format!(
            "{}!({})",
            path_text(&expr_macro.mac.path),
            elided_args(expr_macro.mac.tokens.is_empty())
        ),
        syn::Expr::Index(expr_index) => format!("{}[..]", render_unbounded(&expr_index.expr)?),
        _ => return None,
    };
    Some(text)
}

/// # Returns
///
/// The elided text of an argument list: empty if `is_empty` is set, and `..` otherwise.
const fn elided_args(is_empty: bool) -> &'static str {
    if is_empty { "" } else { ".." }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// # Returns
    ///
    /// The rendering of the expression `text`, as [`render`] gives it.
    ///
    /// # Panics
    ///
    /// Panics if `text` isn't an expression.
    fn rendered(text: &str) -> Option<String> {
        render(&syn::parse_str(text).expect("valid expression"))
    }

    #[test]
    fn calls_and_macros_elide_their_arguments() {
        for (text, expected) in [
            (
                "collection.find(filter).with_options(options)",
                "collection.find(..).with_options(..)",
            ),
            ("store.open()", "store.open()"),
            ("tokio::spawn(run(x))", "tokio::spawn(..)"),
            ("Vec::<u8>::new()", "Vec::new()"),
            ("handle.await?", "handle.await?"),
            ("(self.callback)(x)", "(self.callback)(..)"),
            ("&mut self.pending", "&mut self.pending"),
            ("*rows[0].0", "*rows[..].0"),
            ("tracing::info!(\"x\")", "tracing::info!(..)"),
            ("::std::process::id()", "::std::process::id()"),
        ] {
            assert_eq!(rendered(text).as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn expr_paths_keep_their_qualified_self_and_generic_arguments() {
        for (text, expected) in [
            ("Self::load", "Self::load"),
            ("::std::fs::read", "::std::fs::read"),
            ("str::parse::<u32>", "str::parse::<u32>"),
            ("<T as Load>::load", "<T as Load>::load"),
            (
                "HashMap::<String, Vec<&'a str>>::new",
                "HashMap::<String, Vec<&'a str>>::new",
            ),
            ("<[u8]>::len", "<[u8]>::len"),
            ("<fn(u8) as Call>::call", "<fn(u8) as Call>::call"),
        ] {
            let expr_path: syn::ExprPath = syn::parse_str(text).expect("valid path");
            assert_eq!(expr_path_text(&expr_path), expected, "{text}");
        }
    }

    #[test]
    fn long_method_chains_keep_their_root_and_last_method() {
        let rendered_or_last_method =
            |text: &str| render_or_last_method(&syn::parse_str(text).expect("valid expression"));
        assert_eq!(
            rendered_or_last_method(
                "a_very_long_receiver_name.another_long_method_name().with_context(|| x)"
            )
            .as_deref(),
            Some("a_very_long_receiver_name...with_context(..)")
        );
        assert_eq!(
            rendered_or_last_method(
                "sqlx::query_scalar(QUERY).bind(id).fetch_optional(&pool).await.context(\"a\")?.\
                 with_context(|| b)"
            )
            .as_deref(),
            Some("sqlx::query_scalar(..)...await.context(..)?.with_context(..)")
        );
        assert_eq!(
            rendered_or_last_method(
                "a_very_long_receiver_name_that_fills_the_whole_line_by_itself_alone.into()"
            ),
            None
        );
        assert_eq!(
            rendered_or_last_method("(|| x)().another_long_method_name().with_context(|| x)"),
            None
        );
        assert_eq!(
            rendered_or_last_method("store.open()").as_deref(),
            Some("store.open()")
        );
        assert_eq!(rendered_or_last_method("a + b"), None);
    }

    #[test]
    fn other_expressions_and_long_renderings_are_not_rendered() {
        for text in [
            "|x| x",
            "a + b",
            "async { x }",
            "if a { b } else { c }",
            "a_very_long_receiver_name.another_long_method_name().yet_another_long_one()",
        ] {
            assert_eq!(rendered(text), None, "{text}");
        }
    }
}
