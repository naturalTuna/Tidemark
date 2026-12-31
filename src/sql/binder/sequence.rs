//! Calls of the sequence functions. The sequence must be named by a
//! constant (or a parameter), as it is resolved and locked when binding.

use std::ops::ControlFlow;
use std::sync::Arc;

use super::*;
use crate::sql::sequence::{SeqCall, SeqFunc, Target};

/// The sequence name in a string literal, `'s'::regclass` included.
fn literal_name(e: &ast::Expr) -> Option<&str> {
    match e {
        ast::Expr::Value(v) => match &v.value {
            ast::Value::SingleQuotedString(s) => Some(s),
            _ => None,
        },
        ast::Expr::Nested(e) => literal_name(e),
        ast::Expr::Cast {
            expr,
            data_type: ast::DataType::Text | ast::DataType::Regclass,
            ..
        } => literal_name(expr),
        _ => None,
    }
}

/// The (qualified) name in a text.
pub(super) fn parsed_name(text: &str) -> Result<ast::ObjectName> {
    let dialect = sqlparser::dialect::PostgreSqlDialect {};
    let invalid = || err(code::INVALID_NAME, "invalid name syntax");
    let mut p = sqlparser::parser::Parser::new(&dialect)
        .try_with_sql(text)
        .map_err(|_| invalid())?;
    let name = p.parse_object_name(false).map_err(|_| invalid())?;
    if p.peek_token_ref().token != sqlparser::tokenizer::Token::EOF {
        return Err(invalid());
    }
    Ok(name)
}

/// The relation the text names, folded like an identifier.
fn relation_name(text: &str) -> Result<String> {
    object_name(&parsed_name(text)?)
}

/// The sequences named in calls anywhere in `e` (a stored DEFAULT).
pub fn function_names(e: &ast::Expr) -> Vec<String> {
    let mut out = Vec::new();
    let _ = ast::visit_expressions(e, |e| {
        if let ast::Expr::Function(f) = e
            && object_name(&f.name).is_ok_and(|n| SeqFunc::from_name(&n).is_some())
            && let Some([ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(a)), ..]) =
                function_args(&f.args)
            && let Some(n) = literal_name(a).and_then(|n| relation_name(n).ok())
        {
            out.push(n);
        }
        ControlFlow::<()>::Continue(())
    });
    out
}

impl Binder<'_> {
    /// Binds a call of `func`; `None` if no such function takes that many
    /// arguments.
    pub(super) fn bind_sequence(
        &mut self,
        func: SeqFunc,
        args: &[&ast::Expr],
        scope: &Scope,
        clause: Clause,
    ) -> Result<Option<BExpr>> {
        let session = self
            .env
            .map_or_else(Arc::default, |e| Arc::clone(e.sequences));
        let (target, rest) = match (func, args) {
            (SeqFunc::Lastval, []) => (None, args),
            (SeqFunc::Nextval | SeqFunc::Currval, [name]) => (Some(*name), &args[1..]),
            (SeqFunc::Setval, [name, _] | [name, _, _]) => (Some(*name), &args[1..]),
            _ => return Ok(None),
        };
        let target = match target {
            Some(name) => Some(Arc::new(self.sequence_target(func, name)?)),
            None => None,
        };
        let mut bound = Vec::new();
        for (a, ty) in rest.iter().zip([DataType::Int8, DataType::Bool]) {
            let b = self.bind_expr(a, scope, clause)?;
            bound.push(coerce(b, ty, Coercion::Implicit)?);
        }
        self.volatile += 1;
        let call = SeqCall {
            func,
            target,
            args: bound,
            session,
        };
        Ok(Some(BExpr::known(
            Expr::Sequence(Box::new(call)),
            DataType::Int8,
        )))
    }

    fn sequence_target(&mut self, func: SeqFunc, name: &ast::Expr) -> Result<Target> {
        if self.txn.read_only() && matches!(func, SeqFunc::Nextval | SeqFunc::Setval) {
            return Err(err(
                code::READ_ONLY_SQL_TRANSACTION,
                format!(
                    "cannot execute {}() in a read-only transaction",
                    func.name()
                ),
            ));
        }
        let mut parameter = None;
        if let ast::Expr::Value(v) = name
            && let ast::Value::Placeholder(p) = &v.value
            && let Some((_, values)) = self.params
            && let Some(Value::Text(s)) =
                params::placeholder_index(p).and_then(|n| values.get(n - 1))
        {
            // The plan holds the sequence itself.
            self.reusable = false;
            parameter = Some(s.clone());
        }
        if let ast::Expr::Function(_) = name {
            // pg_get_serial_sequence('t', 'id') is known when it is bound.
            let bound = self.bind_expr(name, &Scope::default(), Clause::Values)?;
            if let Expr::Const(Value::Text(s)) = bound.expr {
                parameter = Some(s);
            }
        }
        let text = match &parameter {
            Some(s) => s,
            None => literal_name(name).ok_or_else(|| {
                SqlError::unsupported(format!(
                    "{}() of a sequence not named by a constant",
                    func.name()
                ))
            })?,
        };
        let name = relation_name(text)?;
        let mode = match func {
            SeqFunc::Currval | SeqFunc::Lastval => LockMode::AccessShare,
            SeqFunc::Nextval | SeqFunc::Setval => LockMode::RowExclusive,
        };
        let r = self.open_relation(&name, RelKind::Sequence, mode)?;
        let any = match func {
            SeqFunc::Nextval => [Privileges::USAGE, Privileges::UPDATE],
            SeqFunc::Setval => [Privileges::UPDATE; 2],
            SeqFunc::Currval | SeqFunc::Lastval => [Privileges::USAGE, Privileges::SELECT],
        };
        let mut allowed = self.trusted;
        for p in any {
            allowed = allowed || self.may(&r, p)?;
        }
        Ok(Target {
            info: self.cat.sequence(self.txn, &r)?,
            pool: self.cat.pool().clone(),
            allowed,
        })
    }
}
