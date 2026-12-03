//! The parts of blocks.

/// # Returns
///
/// The tail expression of `block`: its last statement if that is an expression without `;`.
pub fn tail(block: &syn::Block) -> Option<&syn::Expr> {
    match block.stmts.last() {
        Some(syn::Stmt::Expr(expr, None)) => Some(expr),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use quote::ToTokens;

    use super::*;

    #[test]
    fn the_tail_is_a_last_expression_without_a_semicolon() {
        for (text, expected) in [
            ("{ let r = load(); r }", Some("r")),
            ("{ load(); }", None),
            ("{ let r = load(); }", None),
            ("{}", None),
        ] {
            let block: syn::Block = syn::parse_str(text).expect("valid block");
            assert_eq!(
                tail(&block).map(|tail| tail.to_token_stream().to_string()),
                expected.map(str::to_owned),
                "`{text}`"
            );
        }
    }
}
