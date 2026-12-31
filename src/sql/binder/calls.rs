//! Calls of the functions that act on the session, and of those about
//! privileges and sequences that name their objects.

use std::sync::Arc;

use super::catalog::{literal_text, no_text};
use super::*;
use crate::sql::access::Actor;
use crate::sql::calls::{Caller, SessionCall, SessionFunc};
use crate::sql::expr::{Lookup, Missing};
use crate::sql::pgcatalog;

/// The advisory lock function `name`.
fn lock_function(name: &str) -> Option<SessionFunc> {
    let rest = name.strip_prefix("pg_")?;
    let (rest, only_try) = match rest.strip_prefix("try_") {
        Some(r) => (r, true),
        None => (rest, false),
    };
    let rest = rest.strip_prefix("advisory_")?;
    if rest == "unlock_all" && !only_try {
        return Some(SessionFunc::UnlockAll);
    }
    let (rest, mode) = match rest.strip_suffix("_shared") {
        Some(r) => (r, LockMode::Share),
        None => (rest, LockMode::Exclusive),
    };
    let lock = |xact| SessionFunc::Lock {
        mode,
        xact,
        only_try,
    };
    match rest {
        "lock" => Some(lock(false)),
        "xact_lock" => Some(lock(true)),
        "unlock" if !only_try => Some(SessionFunc::Unlock(mode)),
        _ => None,
    }
}

/// The privileges on tables of `text`, any of which will do (as
/// PostgreSQL's convert_any_priv_string reads them).
fn table_privileges(text: &str) -> Result<Vec<Privileges>> {
    text.split(',')
        .map(|p| {
            let p = p.trim().to_ascii_uppercase();
            Ok(match p.strip_suffix(" WITH GRANT OPTION").unwrap_or(&p) {
                "SELECT" => Privileges::SELECT,
                "INSERT" => Privileges::INSERT,
                "UPDATE" => Privileges::UPDATE,
                "DELETE" => Privileges::DELETE,
                "TRUNCATE" => Privileges::TRUNCATE,
                "REFERENCES" => Privileges::REFERENCES,
                "USAGE" => Privileges::USAGE,
                _ => {
                    return Err(err(
                        code::INVALID_PARAMETER_VALUE,
                        format!("unrecognized privilege type: \"{}\"", p.to_lowercase()),
                    ));
                }
            })
        })
        .collect()
}

impl Binder<'_> {
    /// A call of one of the functions of this module; gives the arguments
    /// back if `name` is not one of them.
    pub(super) fn acting_function(
        &mut self,
        name: &str,
        args: Vec<BExpr>,
    ) -> Result<std::result::Result<BExpr, Vec<BExpr>>> {
        if let Some(func) = lock_function(name) {
            return self.bind_advisory(name, func, args);
        }
        let n = args.len();
        let found = match (name, n) {
            ("set_config", 3) => {
                let mut args = args.into_iter();
                let mut of = |ty| {
                    let a = args.next().unwrap_or_else(no_text);
                    coerce(a, ty, Coercion::Implicit)
                };
                let args = vec![
                    of(DataType::Text)?,
                    of(DataType::Text)?,
                    of(DataType::Bool)?,
                ];
                self.session_call(name, SessionFunc::SetConfig, args, DataType::Text)?
            }
            ("txid_current" | "pg_current_xact_id", 0) => {
                self.reusable = false;
                let xid = self.txn.write_xid()?;
                self.xid(Some(xid))
            }
            ("txid_current_if_assigned" | "pg_current_xact_id_if_assigned", 0) => {
                self.reusable = false;
                let xid = self.txn.xid();
                self.xid(xid)
            }
            ("to_char", 2) if matches!(args[0].ty, Ty::Unknown) => {
                return Err(err(
                    code::AMBIGUOUS_FUNCTION,
                    format!(
                        "function to_char(unknown, {}) is not unique",
                        args[1].ty.name()
                    ),
                ));
            }
            ("pg_get_serial_sequence", 2) => self.serial_sequence(&args[0], &args[1])?,
            (
                "has_table_privilege" | "has_any_column_privilege" | "has_sequence_privilege",
                2 | 3,
            ) => self.relation_privilege(name, args)?,
            // Every role may use the only schema and create in it.
            ("has_schema_privilege", 2 | 3) => {
                BExpr::known(Expr::Const(Value::Bool(true)), DataType::Bool)
            }
            _ => return Ok(Err(args)),
        };
        Ok(Ok(found))
    }

    fn xid(&self, x: Option<crate::txn::Xid>) -> BExpr {
        let v = x.map_or(Value::Null, |x| Value::Int8(x.0.cast_signed()));
        BExpr::known(Expr::Const(v), DataType::Int8)
    }

    fn bind_advisory(
        &mut self,
        name: &str,
        func: SessionFunc,
        args: Vec<BExpr>,
    ) -> Result<std::result::Result<BExpr, Vec<BExpr>>> {
        let small = |a: &BExpr| {
            matches!(
                a.ty,
                Ty::Unknown | Ty::Known(DataType::Int2 | DataType::Int4)
            )
        };
        let whole = |a: &BExpr| small(a) || matches!(a.ty, Ty::Known(DataType::Int8));
        let ty = match (func, args.as_slice()) {
            (SessionFunc::UnlockAll, []) => DataType::Int8,
            (SessionFunc::UnlockAll, _) => return Ok(Err(args)),
            (_, [a]) if whole(a) => DataType::Int8,
            (_, [a, b]) if small(a) && small(b) => DataType::Int4,
            _ => return Ok(Err(args)),
        };
        let args = args
            .into_iter()
            .map(|a| coerce(a, ty, Coercion::Implicit))
            .collect::<Result<_>>()?;
        let gives = match func {
            SessionFunc::Lock { only_try: true, .. } | SessionFunc::Unlock(_) => DataType::Bool,
            // void, whose only value is shown as nothing
            _ => DataType::Text,
        };
        self.session_call(name, func, args, gives).map(Ok)
    }

    fn session_call(
        &mut self,
        name: &str,
        func: SessionFunc,
        args: Vec<Expr>,
        gives: DataType,
    ) -> Result<BExpr> {
        let Some(env) = self.env else {
            return Err(SqlError::unsupported(format!("{name}() here")));
        };
        self.volatile += 1;
        self.reusable = false;
        let settings = (func == SessionFunc::SetConfig)
            .then(|| Arc::new((env.session.clone(), env.db.default_settings())));
        let call = SessionCall {
            name: name.to_owned(),
            func,
            args,
            session: env.calls.clone(),
            caller: Caller {
                txn: self.txn.id(),
                policy: self.txn.policy(),
                interrupt: self.txn.interrupt().cloned(),
                depth: self.txn.savepoint_depth(),
            },
            settings,
        };
        Ok(BExpr::known(Expr::Session(Box::new(call)), gives))
    }

    /// pg_get_serial_sequence(): the sequence of a SERIAL or IDENTITY
    /// column, or one OWNED BY it.
    fn serial_sequence(&mut self, table: &BExpr, column: &BExpr) -> Result<BExpr> {
        const NAME: &str = "pg_get_serial_sequence";
        self.reusable = false;
        let known = |b: &BExpr| matches!(b.expr, Expr::Const(_) | Expr::Param(_));
        if !known(table) || !known(column) {
            // Another column for each row.
            let text = |b: &BExpr| coerce(b.clone(), DataType::Text, Coercion::Implicit);
            let concat = |l, r| Expr::Binary {
                op: BinOp::Concat,
                l: Box::new(l),
                r: Box::new(r),
            };
            let between = Expr::Const(Value::Text(pgcatalog::owned_key("", "")));
            let key = concat(concat(text(table)?, between), text(column)?);
            let found = self.objects()?.owned_sequences().of(key);
            return Ok(BExpr::known(found, DataType::Text));
        }
        let given = (
            self.constant_text(NAME, table)?,
            self.constant_text(NAME, column)?,
        );
        let mut found = Value::Null;
        if let (Some(table), Some(column)) = given {
            let table = object_name(&sequence::parsed_name(&table)?)?;
            let t = self.open_relation(&table, RelKind::Table, LockMode::AccessShare)?;
            let Some(n) = t.columns.iter().position(|c| c.name == column) else {
                return Err(err(
                    code::UNDEFINED_COLUMN,
                    format!("column \"{column}\" of relation \"{table}\" does not exist"),
                ));
            };
            let of = Some((t.oid, u16::try_from(n + 1).unwrap_or(u16::MAX)));
            let sequences = self.cat.sequences(self.txn)?;
            if let Some(s) = sequences.into_iter().find(|s| s.def.owned_by == of) {
                found = Value::Text(format!("public.{}", pgcatalog::quote_ident(&s.name)));
            }
        }
        Ok(BExpr::known(Expr::Const(found), DataType::Text))
    }

    /// has_table_privilege([user,] table, privilege) and its like: the
    /// answer for each relation, by its oid.
    fn relation_privilege(&mut self, name: &str, mut args: Vec<BExpr>) -> Result<BExpr> {
        let null = BExpr::known(Expr::Const(Value::Null), DataType::Bool);
        self.reusable = false;
        let what = args.pop().unwrap_or_else(no_text);
        let table = args.pop().unwrap_or_else(no_text);
        let user = match (args.pop(), self.env) {
            (Some(u), _) => self.constant_text(name, &u)?,
            (None, env) => env.map(|e| e.user.to_owned()),
        };
        let (Some(user), Some(what)) = (user, self.constant_text(name, &what)?) else {
            return Ok(null);
        };
        let need = table_privileges(&what)?;
        let actor = Actor::new(self.cat, self.txn, &user)?;
        if !actor.exists() {
            return Err(err(
                code::UNDEFINED_OBJECT,
                format!("role \"{user}\" does not exist"),
            ));
        }
        let mut values = std::collections::HashMap::new();
        let mut relations = self.cat.tables(self.txn)?;
        relations.extend(self.cat.views(self.txn)?);
        relations.extend(self.cat.sequence_relations(self.txn)?);
        for r in relations {
            let mut may = false;
            for p in &need {
                may = may || actor.holds(self.cat, self.txn, &r, *p)?;
            }
            values.insert(i64::from(r.oid), Value::Bool(may));
        }
        let from = Lookup {
            name: match name {
                "has_table_privilege" => "has_table_privilege",
                "has_sequence_privilege" => "has_sequence_privilege",
                _ => "has_any_column_privilege",
            },
            values,
            names: std::collections::HashMap::new(),
            missing: Missing::Null,
        };
        let table = match literal_text(&table) {
            Some(s) if s.parse::<u32>().is_err() => {
                self.bind_cast(table, &ast::DataType::Regclass)?
            }
            _ => table,
        };
        let oid = coerce(table, DataType::Int8, Coercion::Implicit)?;
        Ok(BExpr::known(from.of(oid), DataType::Bool))
    }
}
