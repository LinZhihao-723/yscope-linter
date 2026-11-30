//! The rules of pass-through and error-building helpers: the signature of a helper fn that may hand
//! back the error it is given, or that builds an error, and the outcomes of a helper that pass on
//! the error it is given, such as the `return error;` and `DbError::Sql(error)` of a classifier
//! that destructures its `error` parameter with a `let`-`else` statement.

use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::Visit;

use crate::diagnostic::Position;
use crate::syntax::span;
use crate::syntax::types::peel_type_parens;

/// What a helper fn's signature and the bindings of its body say about the errors it is given.
pub struct PassThrough {
    /// The name of each input of the helper's signature, by input index, or [`None`] for the
    /// receiver and for a pattern that isn't a plain immutable identifier, since a `mut` parameter
    /// may be changed before it is returned.
    param_names: Vec<Option<String>>,

    rebindings: Vec<Rebinding>,
}

impl PassThrough {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The pass-through facts of the helper with `sig` and `block`.
    pub fn new(sig: &syn::Signature, block: &syn::Block) -> Self {
        let param_names: Vec<Option<String>> = sig
            .inputs
            .iter()
            .map(|input| match input {
                syn::FnArg::Typed(pat_type) => match &*pat_type.pat {
                    syn::Pat::Ident(pat_ident) if is_plain_binding(pat_ident) => {
                        Some(pat_ident.ident.to_string())
                    }
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        let mut rebinding_collector = RebindingCollector {
            param_names: &param_names,
            block_ends: Vec::new(),
            rebindings: Vec::new(),
        };
        rebinding_collector.visit_block(block);
        let rebindings = rebinding_collector.rebindings;
        Self {
            param_names,
            rebindings,
        }
    }

    /// Decides whether `leaf`, a value the helper evaluates to, passes on one of its parameters
    /// unchanged:
    ///
    /// * The parameter itself passes it on, unless another binding of its name is in scope, and so
    ///   does a name that a top-level `let alias = param;` or a catch-all arm of a `match` on the
    ///   parameter, such as `other => other`, binds to it. A name that another pattern of an
    ///   enclosing arm binds is no parameter, and neither is a `mut` binding, such as `mut error`,
    ///   which may be changed before it is returned.
    /// * A tuple variant built around the binding of a destructuring passes the parameter on when
    ///   the variant is the one the destructuring matched, such as `DbError::Sql(error)` after `let
    ///   DbError::Sql(error) = error else { .. };`.
    ///
    /// # Returns
    ///
    /// The input index of the parameter that `leaf` passes on, or [`None`] if it passes on none.
    pub fn passed_param(&self, leaf: &OutcomeLeaf<'_>) -> Option<usize> {
        match leaf.expr {
            syn::Expr::Path(expr_path) => {
                let ident = expr_path.path.get_ident()?;
                let position = span::start_position(ident.span());
                let mut name = ident.to_string();
                for arm_binding in leaf.arm_bindings.iter().rev() {
                    match arm_binding {
                        ArmBinding::Alias { binding, scrutinee } if *binding == name => {
                            name.clone_from(scrutinee);
                        }
                        ArmBinding::Other { names } if names.contains(&name) => return None,
                        ArmBinding::Alias { .. } | ArmBinding::Other { .. } => {}
                    }
                }
                self.param_of(&name, position)
            }
            syn::Expr::Call(call) => {
                let syn::Expr::Path(func) = &*call.func else {
                    return None;
                };
                let [syn::Expr::Path(arg)] = call.args.iter().collect::<Vec<_>>().as_slice() else {
                    return None;
                };
                let ident = arg.path.get_ident()?;
                let position = span::start_position(ident.span());
                let variant = segment_names(&func.path);
                match &self.rebinding_of(&ident.to_string(), position)?.kind {
                    RebindingKind::Destructuring {
                        variant: matched,
                        param_index,
                    } if *matched == variant => Some(*param_index),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// # Returns
    ///
    /// The input index of the parameter that `name` stands for at `position`: the parameter of the
    /// name, or the parameter that a top-level `let alias = param;` binds it to, or [`None`] if
    /// another binding of the name is in scope or it names no parameter.
    fn param_of(&self, name: &str, position: Position) -> Option<usize> {
        match self
            .rebinding_of(name, position)
            .map(|rebinding| &rebinding.kind)
        {
            Some(RebindingKind::Alias { param_index }) => Some(*param_index),
            Some(_) => None,
            None => self
                .param_names
                .iter()
                .position(|param_name| param_name.as_deref() == Some(name)),
        }
    }

    /// # Returns
    ///
    /// The innermost rebinding of `name` in scope at `position`, if any.
    fn rebinding_of(&self, name: &str, position: Position) -> Option<&Rebinding> {
        self.rebindings
            .iter()
            .filter(|rebinding| {
                rebinding.binding == name
                    && rebinding.scope_start <= position
                    && position < rebinding.scope_end
            })
            .max_by_key(|rebinding| rebinding.scope_start)
    }
}

/// A value that a helper's tail or `return` expression may evaluate to, with the bindings of the
/// `match` arms around it.
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the leaf is in.
pub struct OutcomeLeaf<'ast> {
    pub expr: &'ast syn::Expr,

    /// The bindings of the patterns of the enclosing `match` arms, innermost last.
    arm_bindings: Vec<ArmBinding>,
}

/// # Returns
///
/// The values that `expr` may evaluate to, looking through parentheses, blocks, `if` and `match`. A
/// `return` expression is left out, since its value is an outcome of its own.
pub fn outcome_leaves(expr: &syn::Expr) -> Vec<OutcomeLeaf<'_>> {
    let mut leaf_collector = LeafCollector {
        leaves: Vec::new(),
        arm_bindings: Vec::new(),
    };
    leaf_collector.collect(expr);
    leaf_collector.leaves
}

/// Decides whether `sig` is the signature of a helper that builds or passes on a plain error: it
/// isn't `async` or generic over a constant, and returns a type path that [`return_type_path`]
/// finds and that isn't a `Result`, an `Option` or a `Box`.
///
/// # Returns
///
/// The return type, or [`None`] if `sig` isn't such a signature.
pub fn plain_error_type(sig: &syn::Signature) -> Option<&syn::TypePath> {
    if sig.asyncness.is_some()
        || sig
            .generics
            .params
            .iter()
            .any(|param| matches!(param, syn::GenericParam::Const(_)))
    {
        return None;
    }
    let type_path = return_type_path(sig)?;
    let last = type_path.path.segments.last()?;
    let is_wrapper = matches!(last.ident.to_string().as_str(), "Result" | "Option" | "Box");
    (!is_wrapper).then_some(type_path)
}

/// # Returns
///
/// The return type of `sig` if it is a type path without a qualified self type that names no type
/// parameter of the fn, or [`None`] otherwise.
pub fn return_type_path(sig: &syn::Signature) -> Option<&syn::TypePath> {
    let syn::ReturnType::Type(_, return_type) = &sig.output else {
        return None;
    };
    let syn::Type::Path(type_path) = peel_type_parens(return_type) else {
        return None;
    };
    let type_params: Vec<String> = sig
        .generics
        .type_params()
        .map(|type_param| type_param.ident.to_string())
        .collect();
    let names_type_param = type_path.to_token_stream().into_iter().any(|token_tree| {
        matches!(
            &token_tree,
            proc_macro2::TokenTree::Ident(ident) if type_params.contains(&ident.to_string())
        )
    });
    (type_path.qself.is_none() && !names_type_param).then_some(type_path)
}

/// Decides whether `sig` is the signature of a pass-through helper: [`plain_error_type`] holds, and
/// exactly one parameter has a type spelled exactly like the return type.
///
/// # Returns
///
/// The input index of that parameter, the error parameter, or [`None`] if `sig` isn't such a
/// signature.
pub fn error_param(sig: &syn::Signature) -> Option<usize> {
    let return_type = plain_error_type(sig)?.to_token_stream().to_string();
    let mut error_params = sig
        .inputs
        .iter()
        .enumerate()
        .filter(|(_, input)| match input {
            syn::FnArg::Typed(pat_type) => {
                peel_type_parens(&pat_type.ty).to_token_stream().to_string() == return_type
            }
            syn::FnArg::Receiver(_) => false,
        })
        .map(|(input_index, _)| input_index);
    match (error_params.next(), error_params.next()) {
        (Some(input_index), None) => Some(input_index),
        _ => None,
    }
}

/// A binding of a name in a helper's body: a `let` statement, an `if let` or `while let` condition,
/// a `for` loop or a `match` arm.
struct Rebinding {
    kind: RebindingKind,
    binding: String,

    /// The position where the binding comes into scope, such as just past a `let` statement.
    scope_start: Position,

    /// The position where the binding goes out of scope, such as the end of the block of a `let`
    /// statement.
    scope_end: Position,
}

/// The kinds of [`Rebinding`].
enum RebindingKind {
    /// A top-level `let alias = param;`, which binds the parameter with the input index
    /// `param_index` unchanged.
    Alias { param_index: usize },

    /// A top-level `let Variant(binding) = param ..;`, which binds the field of the variant with
    /// the segment names `variant`, such as `["DbError", "Sql"]`, of the parameter with the input
    /// index `param_index`.
    Destructuring {
        variant: Vec<String>,
        param_index: usize,
    },

    /// Any other binding, which binds a value that isn't a parameter.
    Shadow,
}

impl RebindingKind {
    /// # Returns
    ///
    /// The kind and the name of the binding of the top-level `local`, or [`None`] if it doesn't
    /// bind a parameter named in `param_names` with a plain identifier or a one-field tuple variant
    /// pattern.
    fn of_param_let(local: &syn::Local, param_names: &[Option<String>]) -> Option<(Self, String)> {
        let syn::Expr::Path(init) = &*local.init.as_ref()?.expr else {
            return None;
        };
        let param_name = init.path.get_ident()?.to_string();
        let param_index = param_names
            .iter()
            .position(|name| name.as_deref() == Some(param_name.as_str()))?;
        match &local.pat {
            syn::Pat::TupleStruct(pat_tuple_struct) => {
                let [syn::Pat::Ident(pat_ident)] =
                    pat_tuple_struct.elems.iter().collect::<Vec<_>>()[..]
                else {
                    return None;
                };
                if !is_plain_binding(pat_ident) {
                    return None;
                }
                let kind = Self::Destructuring {
                    variant: segment_names(&pat_tuple_struct.path),
                    param_index,
                };
                Some((kind, pat_ident.ident.to_string()))
            }
            syn::Pat::Ident(pat_ident)
                if is_plain_binding(pat_ident) && local.init.as_ref()?.diverge.is_none() =>
            {
                Some((Self::Alias { param_index }, pat_ident.ident.to_string()))
            }
            _ => None,
        }
    }
}

/// Collects the [`Rebinding`]s of a helper's body. Closures, async blocks and nested items are
/// skipped, since none of their values is a value of the helper.
///
/// # Type Parameters
///
/// * `'names` - The lifetime of the helper's parameter names.
struct RebindingCollector<'names> {
    param_names: &'names [Option<String>],

    /// The positions where the blocks around the node being visited end, innermost last.
    block_ends: Vec<Position>,

    rebindings: Vec<Rebinding>,
}

impl RebindingCollector<'_> {
    /// Adds a [`RebindingKind::Shadow`] rebinding, in scope from `scope_start` to `scope_end`, of
    /// each name that `pat` binds.
    fn shadow(&mut self, pat: &syn::Pat, scope_start: Position, scope_end: Position) {
        let mut ident_collector = IdentCollector { names: Vec::new() };
        ident_collector.visit_pat(pat);
        self.rebindings
            .extend(ident_collector.names.into_iter().map(|binding| Rebinding {
                kind: RebindingKind::Shadow,
                binding,
                scope_start,
                scope_end,
            }));
    }
}

impl<'ast> Visit<'ast> for RebindingCollector<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.block_ends
            .push(span::start_position(block.brace_token.span.close()));
        syn::visit::visit_block(self, block);
        self.block_ends.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        syn::visit::visit_local(self, local);
        let scope_start = span::start_position(local.semi_token.span);
        let scope_end = *self
            .block_ends
            .last()
            .expect("a `let` statement is inside a block");
        if self.block_ends.len() == 1
            && let Some((kind, binding)) = RebindingKind::of_param_let(local, self.param_names)
        {
            self.rebindings.push(Rebinding {
                kind,
                binding,
                scope_start,
                scope_end,
            });
            return;
        }
        self.shadow(&local.pat, scope_start, scope_end);
    }

    fn visit_expr_if(&mut self, expr_if: &'ast syn::ExprIf) {
        syn::visit::visit_expr_if(self, expr_if);
        let scope_end = span::start_position(expr_if.then_branch.brace_token.span.close());
        for pat in let_condition_patterns(&expr_if.cond) {
            self.shadow(pat, span::start_position(expr_if.cond.span()), scope_end);
        }
    }

    fn visit_expr_while(&mut self, expr_while: &'ast syn::ExprWhile) {
        syn::visit::visit_expr_while(self, expr_while);
        let scope_end = span::start_position(expr_while.body.brace_token.span.close());
        for pat in let_condition_patterns(&expr_while.cond) {
            self.shadow(pat, span::start_position(expr_while.cond.span()), scope_end);
        }
    }

    fn visit_expr_for_loop(&mut self, expr_for_loop: &'ast syn::ExprForLoop) {
        syn::visit::visit_expr_for_loop(self, expr_for_loop);
        self.shadow(
            &expr_for_loop.pat,
            span::start_position(expr_for_loop.body.brace_token.span.open()),
            span::start_position(expr_for_loop.body.brace_token.span.close()),
        );
    }

    /// A catch-all arm that binds the name of the scrutinee binds the same value, so it is no
    /// rebinding, such as `error => error` in `match error`.
    fn visit_expr_match(&mut self, expr_match: &'ast syn::ExprMatch) {
        syn::visit::visit_expr_match(self, expr_match);
        let scrutinee = match &*expr_match.expr {
            syn::Expr::Path(expr_path) => expr_path.path.get_ident(),
            _ => None,
        };
        for arm in &expr_match.arms {
            if let syn::Pat::Ident(pat_ident) = &arm.pat
                && is_plain_binding(pat_ident)
                && scrutinee.is_some_and(|scrutinee| *scrutinee == pat_ident.ident)
            {
                continue;
            }
            self.shadow(
                &arm.pat,
                span::start_position(arm.pat.span()),
                span::end_position(arm.body.span()),
            );
        }
    }

    fn visit_expr_closure(&mut self, _closure: &'ast syn::ExprClosure) {}

    fn visit_expr_async(&mut self, _expr_async: &'ast syn::ExprAsync) {}

    fn visit_item(&mut self, _item: &'ast syn::Item) {}
}

/// What the pattern of a `match` arm binds.
#[derive(Clone)]
enum ArmBinding {
    /// A catch-all `binding` of a `match` on the name `scrutinee`, which binds the scrutinee
    /// unchanged.
    Alias { binding: String, scrutinee: String },

    /// The `names` that any other pattern binds.
    Other { names: Vec<String> },
}

/// Collects the leaves of [`outcome_leaves`].
///
/// # Type Parameters
///
/// * `'ast` - The lifetime of the syntax tree the leaves are in.
struct LeafCollector<'ast> {
    leaves: Vec<OutcomeLeaf<'ast>>,

    /// The bindings of the `match` arms around the expression being collected, innermost last.
    arm_bindings: Vec<ArmBinding>,
}

impl<'ast> LeafCollector<'ast> {
    /// Adds the leaves of `expr`.
    fn collect(&mut self, expr: &'ast syn::Expr) {
        match expr {
            syn::Expr::Paren(expr_paren) => self.collect(&expr_paren.expr),
            syn::Expr::Block(expr_block) => self.collect_block(&expr_block.block),
            syn::Expr::Unsafe(expr_unsafe) => self.collect_block(&expr_unsafe.block),
            syn::Expr::If(expr_if) => {
                self.collect_block(&expr_if.then_branch);
                if let Some((_, else_branch)) = &expr_if.else_branch {
                    self.collect(else_branch);
                }
            }
            syn::Expr::Match(expr_match) => {
                let scrutinee = match &*expr_match.expr {
                    syn::Expr::Path(expr_path) => {
                        expr_path.path.get_ident().map(ToString::to_string)
                    }
                    _ => None,
                };
                for arm in &expr_match.arms {
                    let arm_binding = match (&arm.pat, &scrutinee) {
                        (syn::Pat::Ident(pat_ident), Some(scrutinee))
                            if is_plain_binding(pat_ident) =>
                        {
                            ArmBinding::Alias {
                                binding: pat_ident.ident.to_string(),
                                scrutinee: scrutinee.clone(),
                            }
                        }
                        _ => {
                            let mut ident_collector = IdentCollector { names: Vec::new() };
                            ident_collector.visit_pat(&arm.pat);
                            ArmBinding::Other {
                                names: ident_collector.names,
                            }
                        }
                    };
                    self.arm_bindings.push(arm_binding);
                    self.collect(&arm.body);
                    self.arm_bindings.pop();
                }
            }
            syn::Expr::Return(_) => {}
            _ => self.leaves.push(OutcomeLeaf {
                expr,
                arm_bindings: self.arm_bindings.clone(),
            }),
        }
    }

    /// Adds the leaves of `block`'s tail expression, if it has one.
    fn collect_block(&mut self, block: &'ast syn::Block) {
        if let Some(syn::Stmt::Expr(tail, None)) = block.stmts.last() {
            self.collect(tail);
        }
    }
}

/// Collects the names that a pattern binds.
struct IdentCollector {
    names: Vec<String>,
}

impl<'ast> Visit<'ast> for IdentCollector {
    fn visit_pat_ident(&mut self, pat_ident: &'ast syn::PatIdent) {
        self.names.push(pat_ident.ident.to_string());
        syn::visit::visit_pat_ident(self, pat_ident);
    }
}

/// # Returns
///
/// Whether `pat_ident` binds its value as it is: not `mut`, by reference or with a subpattern.
const fn is_plain_binding(pat_ident: &syn::PatIdent) -> bool {
    pat_ident.by_ref.is_none() && pat_ident.mutability.is_none() && pat_ident.subpat.is_none()
}

/// # Returns
///
/// The identifiers of `path`'s segments.
fn segment_names(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect()
}

/// # Returns
///
/// The patterns of the `let` expressions of the condition `cond` of an `if` or a `while`, also in a
/// `&&` chain.
fn let_condition_patterns(cond: &syn::Expr) -> Vec<&syn::Pat> {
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

#[cfg(test)]
mod tests {
    use syn::visit::Visit;

    use super::*;
    use crate::rules::errors_doc::file_index::ExitCollector;

    /// # Returns
    ///
    /// The input index that each outcome leaf of `source_text`'s only fn passes on, in the order of
    /// its tail's leaves and then its `return` values.
    fn passed_params(source_text: &str) -> Vec<Option<usize>> {
        let syn::Item::Fn(item_fn) = &syn::parse_file(source_text).expect("valid file").items[0]
        else {
            panic!("the first item isn't a fn");
        };
        let pass_through = PassThrough::new(&item_fn.sig, &item_fn.block);
        let mut exit_collector = ExitCollector::default();
        exit_collector.visit_block(&item_fn.block);
        let tail = match item_fn.block.stmts.last() {
            Some(syn::Stmt::Expr(tail, None)) => Some(tail),
            _ => None,
        };
        tail.into_iter()
            .chain(exit_collector.returned)
            .flat_map(outcome_leaves)
            .map(|leaf| pass_through.passed_param(&leaf))
            .collect()
    }

    /// # Returns
    ///
    /// The error parameter of the signature of `source_text`'s only fn, as [`error_param`] finds
    /// it.
    fn error_param_of(source_text: &str) -> Option<usize> {
        let syn::Item::Fn(item_fn) = &syn::parse_file(source_text).expect("valid file").items[0]
        else {
            panic!("the first item isn't a fn");
        };
        error_param(&item_fn.sig)
    }

    #[test]
    fn destructured_parameters_rewrapped_in_their_variant_are_passed_on() {
        let source_text =
            "fn classify(chunk: &[u8], error: DbError) -> DbError {\n    let DbError::Sql(error) \
             = error else {\n        return error;\n    };\n    if rejected(&error) {\n        \
             return DbError::PayloadRejected(error);\n    }\n    match probe() {\n        Ok(_) \
             => DbError::Other(error),\n        _ => DbError::Sql(error),\n    }\n}";
        assert_eq!(passed_params(source_text), [None, Some(1), Some(1), None]);
    }

    #[test]
    fn parameters_returned_unchanged_are_passed_on_until_rebound() {
        let source_text = "fn classify(&self, error: Error) -> Error {\n    if retryable(&error) \
                           {\n        return error;\n    }\n    let Error::Io(error) = error else \
                           { return Error::Fatal; };\n    error\n}";
        assert_eq!(passed_params(source_text), [None, Some(1), None]);
    }

    #[test]
    fn error_param_requires_exactly_one_parameter_typed_like_the_plain_return_type() {
        for (source_text, expected) in [
            ("fn c(error: Error) -> Error { error }", Some(0)),
            (
                "fn c(&self, row: &Row, error: Error) -> Error { error }",
                Some(2),
            ),
            ("fn c(error: sqlx::Error) -> sqlx::Error { error }", Some(0)),
            ("async fn c(error: Error) -> Error { error }", None),
            (
                "fn c<const N: usize>(error: Error) -> Error { error }",
                None,
            ),
            (
                "fn c<E: Into<Error>>(error: E) -> Error { error.into() }",
                None,
            ),
            ("fn c<E>(error: E) -> E { error }", None),
            ("fn c(error: sqlx::Error) -> Error { error.into() }", None),
            ("fn c(a: Error, b: Error) -> Error { a }", None),
            ("fn c() -> Error { Error::A }", None),
            (
                "fn c(error: Result<(), Error>) -> Result<(), Error> { error }",
                None,
            ),
            ("fn c(error: Box<Error>) -> Box<Error> { error }", None),
            (
                "fn c(error: Option<Error>) -> Option<Error> { error }",
                None,
            ),
            ("fn c(error: &Error) -> &Error { error }", None),
            ("fn c(error: impl Error) -> impl Error { error }", None),
        ] {
            assert_eq!(error_param_of(source_text), expected, "`{source_text}`");
        }
    }

    #[test]
    fn other_bindings_of_the_parameters_name_end_the_parameter_in_their_scope() {
        let cases = [
            (
                "let error = Error::Wrapped(Box::new(error));\nerror",
                &[None][..],
            ),
            ("let error = other_err();\nerror", &[None]),
            ("let error = Error::Rejected;\nerror", &[None]),
            ("let error: Error = alias;\nerror", &[None]),
            (
                "if flag() {\nlet error = convert(error);\nreturn error;\n}\nerror",
                &[Some(0), None],
            ),
            ("{\nlet error = convert(error);\nerror\n}", &[None]),
            (
                "if let Some(error) = maybe(&error) {\nreturn error;\n}\nerror",
                &[Some(0), None],
            ),
            (
                "while let Some(error) = next() {\nreturn error;\n}\nerror",
                &[Some(0), None],
            ),
            (
                "for error in more() {\nreturn error;\n}\nerror",
                &[Some(0), None],
            ),
            (
                "match maybe(&error) {\nSome(error) => return error,\nNone => {}\n}\nerror",
                &[Some(0), None],
            ),
            (
                "match error {\nError::A => return Error::B,\nerror => error,\n}",
                &[Some(0), None],
            ),
        ];
        for (body, expected) in cases {
            let source_text = format!("fn classify(error: Error) -> Error {{\n{body}\n}}");
            assert_eq!(passed_params(&source_text), expected, "`{body}`");
        }
    }

    #[test]
    fn mutable_bindings_of_the_parameter_do_not_pass_it_on() {
        let cases = [
            (
                "fn classify(mut error: Error) -> Error {\nerror\n}",
                &[None][..],
            ),
            (
                "fn classify(mut error: Error) -> Error {\nif big(&error) {\nerror = \
                 Error::Other;\n}\nerror\n}",
                &[None],
            ),
            (
                "fn classify(mut error: Error) -> Error {\nlet _ = std::mem::replace(&mut error, \
                 Error::Other);\nerror\n}",
                &[None],
            ),
            (
                "fn classify(error: Error) -> Error {\nlet mut alias = error;\nalias = \
                 Error::Other;\nalias\n}",
                &[None],
            ),
            (
                "fn classify(error: Error) -> Error {\nlet Error::Sql(mut inner) = error else \
                 {\nreturn error;\n};\ninner.touch();\nError::Sql(inner)\n}",
                &[None, Some(0)],
            ),
            (
                "fn classify(error: Error) -> Error {\nmatch error {\nmut other => other,\n}\n}",
                &[None],
            ),
            (
                "fn classify(error: Error) -> Error {\nmatch error {\nmut error => return \
                 error,\n}\n}",
                &[None],
            ),
        ];
        for (source_text, expected) in cases {
            assert_eq!(passed_params(source_text), expected, "`{source_text}`");
        }
    }

    #[test]
    fn identifier_patterns_rebinding_the_parameter_pass_it_on() {
        let source_text = "fn classify(error: Error) -> Error {\n    let alias = error;\n    if \
                           big(&alias) {\n        return alias;\n    }\n    match alias {\n    \
                           Error::Sql(e) if big(&e) => Error::PayloadRejected(e),\n        \
                           Error::Io(error) => error,\n        other => other,\n    }\n}";
        assert_eq!(passed_params(source_text), [None, None, Some(0), Some(0)]);
    }
}
