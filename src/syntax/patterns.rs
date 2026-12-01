//! The names that patterns bind, and the patterns of `let` conditions.

/// # Returns
///
/// The names that `pat` binds, in order, including inside tuple, struct, slice, reference, `|` and
/// guarded patterns. A unit variant or a constant, such as `None`, may be among them.
pub fn idents(pat: &syn::Pat) -> Vec<String> {
    let mut idents = Vec::new();
    collect_idents(pat, &mut idents);
    idents
}

/// # Returns
///
/// The patterns of the `let` expressions of the condition `cond` of an `if` or a `while`, also in a
/// `&&` chain.
pub fn let_condition_patterns(cond: &syn::Expr) -> Vec<&syn::Pat> {
    match cond {
        syn::Expr::Let(expr_let) => vec![&*expr_let.pat],
        syn::Expr::Paren(expr_paren) => let_condition_patterns(&expr_paren.expr),
        syn::Expr::Binary(expr_binary) if matches!(expr_binary.op, syn::BinOp::And(_)) => {
            let mut patterns = let_condition_patterns(&expr_binary.left);
            patterns.extend(let_condition_patterns(&expr_binary.right));
            patterns
        }
        _ => Vec::new(),
    }
}

/// Adds the names that `pat` binds to `idents`, as [`idents`] describes.
fn collect_idents(pat: &syn::Pat, idents: &mut Vec<String>) {
    match pat {
        syn::Pat::Ident(pat_ident) => {
            idents.push(pat_ident.ident.to_string());
            if let Some((_, subpat)) = &pat_ident.subpat {
                collect_idents(subpat, idents);
            }
        }
        syn::Pat::Or(pat_or) => {
            for case in &pat_or.cases {
                collect_idents(case, idents);
            }
        }
        syn::Pat::Paren(pat_paren) => collect_idents(&pat_paren.pat, idents),
        syn::Pat::Reference(pat_reference) => collect_idents(&pat_reference.pat, idents),
        syn::Pat::Slice(pat_slice) => {
            for elem in &pat_slice.elems {
                collect_idents(elem, idents);
            }
        }
        syn::Pat::Struct(pat_struct) => {
            for field in &pat_struct.fields {
                collect_idents(&field.pat, idents);
            }
        }
        syn::Pat::Tuple(pat_tuple) => {
            for elem in &pat_tuple.elems {
                collect_idents(elem, idents);
            }
        }
        syn::Pat::TupleStruct(pat_tuple_struct) => {
            for elem in &pat_tuple_struct.elems {
                collect_idents(elem, idents);
            }
        }
        syn::Pat::Type(pat_type) => collect_idents(&pat_type.pat, idents),
        syn::Pat::Guard(pat_guard) => collect_idents(&pat_guard.pat, idents),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idents_are_the_names_a_pattern_binds_in_order() {
        for (text, expected) in [
            ("e", &["e"][..]),
            ("Err(e)", &["e"]),
            ("(a, Some(b)) | (a, b)", &["a", "b", "a", "b"]),
            ("S { x, y: [first, ..] }", &["x", "first"]),
            ("&(ref r @ Some(inner))", &["r", "inner"]),
            ("Ok(_) | Err(Error::Closed)", &[]),
        ] {
            let pat =
                syn::parse::Parser::parse_str(syn::Pat::parse_multi, text).expect("valid pattern");
            assert_eq!(idents(&pat), expected, "`{text}`");
        }
    }
}
