//! Binding what queries over the system catalogs use: the views themselves,
//! `x::regclass` and the like, functions that look an oid up, arrays in
//! text form, and functions in FROM.

use super::*;
use crate::sql::arrays;
use crate::sql::expr::{Lookup, Missing};
use crate::sql::infoschema;
use crate::sql::params;
use crate::sql::pgcatalog::{self, Objects};
use crate::sql::plan::TableFunc;
use crate::sql::settings::Current;

/// The types whose values are oids shown as names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reg {
    Class,
    Type,
    Namespace,
}

/// What a cast converts to.
pub(super) enum CastTo {
    Type(DataType),
    Array(DataType),
    Reg(Reg),
}

/// The last part of a name that may be qualified with `pg_catalog`.
fn builtin_name(n: &ast::ObjectName) -> Option<&ast::Ident> {
    match n.0.as_slice() {
        [ast::ObjectNamePart::Identifier(i)] => Some(i),
        [
            ast::ObjectNamePart::Identifier(s),
            ast::ObjectNamePart::Identifier(i),
        ] if ident(s) == "pg_catalog" => Some(i),
        _ => None,
    }
}

/// The name of a function, `pg_catalog.` left out, and
/// `information_schema.` of the one that schema has here.
pub(super) fn function_name(n: &ast::ObjectName) -> Result<String> {
    match builtin_name(n) {
        Some(i) => Ok(ident(i)),
        None => object_name(n),
    }
}

/// The name of a relation to read. The views of information_schema keep
/// their schema; those of pg_catalog are found with it and without.
pub(super) fn relation_name(n: &ast::ObjectName) -> Result<String> {
    let [
        ast::ObjectNamePart::Identifier(s),
        ast::ObjectNamePart::Identifier(i),
    ] = n.0.as_slice()
    else {
        return object_name(n);
    };
    let (schema, name) = (ident(s), ident(i));
    let found = match schema.as_str() {
        "pg_catalog" if sysviews::is_view(&name) || name.starts_with("sys_") => name,
        "information_schema" => format!("{schema}.{name}"),
        "pg_catalog" => format!("{schema}.{name}"),
        _ => return object_name(n),
    };
    if found.contains('.') && !sysviews::is_view(&found) {
        return Err(err(
            code::UNDEFINED_TABLE,
            format!("relation \"{found}\" does not exist"),
        ));
    }
    Ok(found)
}

impl CastTo {
    pub(super) fn of(t: &ast::DataType) -> Result<Self> {
        use ast::DataType as T;
        let custom = match t {
            T::Regclass => return Ok(CastTo::Reg(Reg::Class)),
            T::Array(ast::ArrayElemTypeDef::SquareBracket(of, _)) => {
                return match CastTo::of(of)? {
                    CastTo::Type(t) => Ok(CastTo::Array(t)),
                    _ => Err(SqlError::unsupported(format!("type {t}"))),
                };
            }
            T::Custom(name, mods) if mods.is_empty() => builtin_name(name),
            _ => None,
        };
        let Some(name) = custom else {
            return data_type(t).map(CastTo::Type);
        };
        Ok(match ident(name).as_str() {
            "regclass" => CastTo::Reg(Reg::Class),
            "regtype" => CastTo::Reg(Reg::Type),
            "regnamespace" => CastTo::Reg(Reg::Namespace),
            "oid" => CastTo::Type(DataType::Int8),
            "name" | "char" => CastTo::Type(DataType::Text),
            n => match pgcatalog::type_named(n) {
                Some(t) => CastTo::Type(t),
                None => return data_type(t).map(CastTo::Type),
            },
        })
    }

    /// The name of a column that is a cast to `t`, if [`data_type_name`]
    /// does not know it.
    pub(super) fn column_name(t: &ast::DataType) -> Option<&'static str> {
        match CastTo::of(t).ok()? {
            CastTo::Reg(Reg::Class) => Some("regclass"),
            CastTo::Reg(Reg::Type) => Some("regtype"),
            CastTo::Reg(Reg::Namespace) => Some("regnamespace"),
            _ => None,
        }
    }
}

/// The schema of a relation called `name` (information_schema's views have
/// it in their name).
pub(super) fn schema_of(name: &str) -> &'static str {
    if infoschema::NAMES.contains(&format!("information_schema.{name}").as_str()) {
        "information_schema"
    } else if (sysviews::is_view(name) && name.starts_with("pg_")) || name.starts_with("sys_") {
        "pg_catalog"
    } else {
        "public"
    }
}

/// A NULL of type text.
fn no_text() -> BExpr {
    BExpr::known(Expr::Const(Value::Null), DataType::Text)
}

/// The value of a string literal.
fn literal_text(b: &BExpr) -> Option<&str> {
    match (&b.expr, &b.ty) {
        (Expr::Const(Value::Text(s)), Ty::Unknown | Ty::Known(DataType::Text)) => Some(s),
        _ => None,
    }
}

impl Binder<'_> {
    /// The text a function needs when the query is bound: of a literal, or
    /// of a parameter, whose value the plan then holds.
    fn constant_text(&mut self, function: &str, b: &BExpr) -> Result<Option<String>> {
        let v = match (&b.expr, self.params) {
            (Expr::Const(v), _) => Some(v),
            (Expr::Param(i), Some((_, values))) => {
                self.reusable = false;
                values.get(*i)
            }
            _ => None,
        };
        match v {
            Some(Value::Text(s)) => Ok(Some(s.clone())),
            Some(Value::Null) => Ok(None),
            _ => Err(SqlError::unsupported(format!(
                "{function}() of other than a literal or a parameter"
            ))),
        }
    }

    /// Everything in the catalogs, read at the first use in the statement.
    fn objects(&mut self) -> Result<Arc<Objects>> {
        // What is read is of now.
        self.reusable = false;
        if let Some(o) = &self.objects {
            return Ok(o.clone());
        }
        let o = Arc::new(Objects::read(self.cat, self.txn, self.env)?);
        self.objects = Some(o.clone());
        Ok(o)
    }

    /// The rows of a system view, or `None` if `name` is not one.
    pub(super) fn system_view(&mut self, name: &str) -> Result<Option<sysviews::ViewRows>> {
        if pgcatalog::NAMES.contains(&name) {
            let o = self.objects()?;
            return pgcatalog::view(name, &o, self.cat);
        }
        if infoschema::NAMES.contains(&name) {
            return Ok(infoschema::view(name, &*self.objects()?));
        }
        let v = sysviews::view(name, self.cat, self.txn, self.env)?;
        if v.is_some() {
            self.reusable = false;
        }
        Ok(v)
    }

    fn reg_names(&mut self, reg: Reg) -> Result<Arc<Lookup>> {
        let (name, values) = match reg {
            Reg::Class => ("regclass", self.objects()?.class_names()),
            Reg::Type => ("regtype", pgcatalog::type_names()),
            Reg::Namespace => ("regnamespace", pgcatalog::namespace_names()),
        };
        Ok(Arc::new(Lookup {
            name,
            values,
            missing: Missing::Number,
        }))
    }

    /// The oid of the relation, type or schema a string names.
    fn reg_oid(&mut self, reg: Reg, text: &str) -> Result<Option<i64>> {
        let text = text.trim();
        if text == "-" {
            return Ok(Some(0));
        }
        if let Ok(n) = text.parse::<u32>() {
            return Ok(Some(i64::from(n)));
        }
        if reg == Reg::Type {
            let dialect = sqlparser::dialect::PostgreSqlDialect {};
            let parsed = sqlparser::parser::Parser::new(&dialect)
                .try_with_sql(text)
                .and_then(|mut p| p.parse_data_type());
            return Ok(match parsed.map(|t| CastTo::of(&t)) {
                Ok(Ok(CastTo::Type(t))) => Some(i64::from(t.oid())),
                _ => None,
            });
        }
        let name = sequence::parsed_name(text)?;
        if reg == Reg::Namespace {
            let name = object_name(&name)?;
            let mut names = pgcatalog::namespace_names().into_iter();
            return Ok(names
                .find(|(_, v)| matches!(v, Value::Text(n) if *n == name))
                .map(|(o, _)| o));
        }
        let name = match builtin_name(&name) {
            Some(i) => ident(i),
            None => object_name(&name)?,
        };
        Ok(self.objects()?.class_oid(&name))
    }

    pub(super) fn bind_cast(&mut self, b: BExpr, to: &ast::DataType) -> Result<BExpr> {
        let reg = match CastTo::of(to)? {
            CastTo::Type(t) => return Ok(BExpr::known(coerce(b, t, Coercion::Explicit)?, t)),
            CastTo::Array(t) => {
                if let (Expr::Param(i), Ty::Unknown) = (&b.expr, &b.ty) {
                    self.param_oids.push((*i, params::array_oid(t)));
                }
                return Ok(BExpr {
                    expr: coerce(b, DataType::Text, Coercion::Explicit)?,
                    ty: Ty::Array(t),
                });
            }
            CastTo::Reg(r) => r,
        };
        let expr = match (literal_text(&b), &b.ty) {
            (Some(name), _) => match self.reg_oid(reg, name)? {
                Some(oid) => Expr::Const(Value::Int8(oid)),
                None => {
                    let (code, what) = match reg {
                        Reg::Class => (code::UNDEFINED_TABLE, "relation"),
                        Reg::Type => (code::UNDEFINED_OBJECT, "type"),
                        Reg::Namespace => (code::INVALID_SCHEMA_NAME, "schema"),
                    };
                    return Err(err(code, format!("{what} \"{name}\" does not exist")));
                }
            },
            (_, Ty::Reg(_)) => b.expr,
            (_, Ty::Known(DataType::Int2 | DataType::Int4 | DataType::Int8)) => {
                coerce(b, DataType::Int8, Coercion::Implicit)?
            }
            _ if matches!(b.expr, Expr::Const(Value::Null)) => b.expr,
            _ => {
                return Err(SqlError::unsupported(format!(
                    "a cast to {to} of other than a literal or an oid"
                )));
            }
        };
        let names = self.reg_names(reg)?;
        Ok(BExpr {
            expr,
            ty: Ty::Reg(names),
        })
    }

    /// `b` as a column of a result: an oid that shows as a name becomes the
    /// name, but where a subquery's rows are only compared with others.
    pub(super) fn as_column(&self, b: BExpr) -> Result<BExpr> {
        match b.ty {
            Ty::Reg(_) if !self.comparing => Ok(BExpr::known(
                coerce(b, DataType::Text, Coercion::Implicit)?,
                DataType::Text,
            )),
            _ => Ok(b),
        }
    }

    /// `x = ANY (array)`.
    pub(super) fn bind_any(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let mut right = right;
        while let ast::Expr::Nested(e) = right {
            right = e;
        }
        if let ast::Expr::Subquery(q) = right {
            let e = ast::Expr::In {
                expr: Box::new(left.clone()),
                target: ast::InTarget::Subquery(q.clone()),
                negated: false,
                global: false,
            };
            return self.bind_expr(&e, scope, clause);
        }
        let x = self.bind_expr(left, scope, clause)?;
        let items = if let ast::Expr::Array(a) = right {
            a.elem
                .iter()
                .map(|e| self.bind_expr(e, scope, clause))
                .collect::<Result<Vec<_>>>()?
        } else {
            let array = self.bind_expr(right, scope, clause)?;
            let element = match &array.ty {
                Ty::Array(t) => Some(*t),
                Ty::Unknown | Ty::Known(DataType::Text) => None,
                _ => {
                    return Err(err(
                        code::WRONG_OBJECT_TYPE,
                        "op ANY/ALL (array) requires array on right side",
                    ));
                }
            };
            if let (Expr::Param(i), Ty::Unknown, Ty::Known(t)) =
                (&array.expr, &array.ty, plain_ty(&x.ty))
            {
                self.param_oids.push((*i, params::array_oid(t)));
            }
            let Expr::Const(Value::Text(s)) = &array.expr else {
                return self.in_array(x, array);
            };
            arrays::parse(s)?
                .into_iter()
                .map(|v| {
                    let v = BExpr {
                        expr: Expr::Const(v.map_or(Value::Null, Value::Text)),
                        ty: Ty::Unknown,
                    };
                    match element {
                        Some(t) => Ok(BExpr::known(coerce(v, t, Coercion::Explicit)?, t)),
                        None => Ok(v),
                    }
                })
                .collect::<Result<_>>()?
        };
        in_list(x, items, false)
    }

    /// `x = ANY (array)` for an array known only when it runs: the text
    /// forms are compared.
    fn in_array(&mut self, x: BExpr, array: BExpr) -> Result<BExpr> {
        let comparable = match plain_ty(&x.ty) {
            Ty::Unknown => true,
            Ty::Known(t) => {
                is_text(t)
                    || matches!(
                        t,
                        DataType::Int2
                            | DataType::Int4
                            | DataType::Int8
                            | DataType::Bool
                            | DataType::Uuid
                    )
            }
            _ => false,
        };
        if !comparable {
            return Err(SqlError::unsupported(format!(
                "ANY (array) for type {} other than with a constant array",
                x.ty.name()
            )));
        }
        // An oid, not its name.
        let x = BExpr {
            ty: plain_ty(&x.ty),
            expr: x.expr,
        };
        let args = vec![
            coerce(x, DataType::Text, Coercion::Explicit)?,
            coerce(array, DataType::Text, Coercion::Implicit)?,
        ];
        let func = Func::InArray;
        Ok(BExpr::known(Expr::Func { func, args }, DataType::Bool))
    }

    /// `array[i]`.
    pub(super) fn bind_subscript(
        &mut self,
        root: &ast::Expr,
        chain: &[ast::AccessExpr],
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let other = || SqlError::unsupported("field access other than one subscript");
        let Some((ast::AccessExpr::Subscript(ast::Subscript::Index { index }), names)) =
            chain.split_last()
        else {
            return Err(other());
        };
        let array = if names.is_empty() {
            self.bind_expr(root, scope, clause)?
        } else {
            // table.column[i]
            let mut path = match root {
                ast::Expr::Identifier(i) => vec![i.clone()],
                ast::Expr::CompoundIdentifier(path) => path.clone(),
                _ => return Err(other()),
            };
            for n in names {
                match n {
                    ast::AccessExpr::Dot(ast::Expr::Identifier(i)) => path.push(i.clone()),
                    _ => return Err(other()),
                }
            }
            self.bind_expr(&ast::Expr::CompoundIdentifier(path), scope, clause)?
        };
        let index = self.bind_expr(index, scope, clause)?;
        let element = match &array.ty {
            Ty::Array(t) => Some(*t),
            // An array column of a system view: its elements are typed by
            // what they are used with.
            Ty::Known(DataType::Text) => None,
            t => {
                let t = match t {
                    Ty::Known(DataType::Varchar(_)) => DataType::Varchar(None).to_string(),
                    Ty::Known(DataType::Numeric(_)) => NUMERIC.to_string(),
                    t => t.name(),
                };
                return Err(err(
                    code::DATATYPE_MISMATCH,
                    format!("cannot subscript type {t} because it does not support subscripting"),
                ));
            }
        };
        let item = Expr::Func {
            func: Func::ArrayItem,
            args: vec![
                coerce(array, DataType::Text, Coercion::Implicit)?,
                coerce(index, DataType::Int4, Coercion::Assignment)?,
            ],
        };
        Ok(match element {
            None => BExpr {
                expr: item,
                ty: Ty::Unknown,
            },
            Some(t) => BExpr::known(
                coerce(BExpr::known(item, DataType::Text), t, Coercion::Explicit)?,
                t,
            ),
        })
    }

    /// `ARRAY[a, b, ...]`.
    pub(super) fn bind_array(
        &mut self,
        a: &ast::Array,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let items = a
            .elem
            .iter()
            .map(|e| self.bind_expr(e, scope, clause))
            .collect::<Result<Vec<_>>>()?;
        let tys: Vec<&Ty> = items.iter().map(|i| &i.ty).collect();
        let ty = known(&common_type(&tys, "ARRAY")?)?;
        let args = items
            .into_iter()
            .map(|i| {
                let i = BExpr::known(coerce(i, ty, Coercion::Implicit)?, ty);
                coerce(i, DataType::Text, Coercion::Explicit)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut expr = Expr::Func {
            func: Func::ArrayOf,
            args,
        };
        if expr.is_constant() && self.params.is_none() {
            expr = Expr::Const(expr.eval(&[])?);
        }
        Ok(BExpr {
            expr,
            ty: Ty::Array(ty),
        })
    }

    /// `ARRAY(SELECT ...)`.
    pub(super) fn bind_array_subquery(
        &mut self,
        q: &ast::Query,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let (plan, ty, params) = self.bind_column_subquery(q, scope, clause, false)?;
        Ok(BExpr {
            expr: Expr::SubPlan(Box::new(SubPlan {
                plan,
                kind: SubKind::Array,
                params,
                result: None,
            })),
            ty: Ty::Array(ty),
        })
    }

    /// A call of a function over the catalogs; gives the arguments back if
    /// `name` is not one of them.
    pub(super) fn catalog_function(
        &mut self,
        name: &str,
        args: Vec<BExpr>,
    ) -> Result<std::result::Result<BExpr, Vec<BExpr>>> {
        let int8 = |b: BExpr| coerce(b, DataType::Int8, Coercion::Implicit);
        let n = args.len();
        let found = match (name, n) {
            // Definitions are kept as text.
            ("pg_get_expr", 2 | 3) => args.into_iter().next().unwrap_or_else(no_text),
            // There are no comments, rules, triggers or statistics objects.
            ("obj_description", 1 | 2)
            | ("shobj_description" | "col_description", 2)
            | ("pg_get_ruledef" | "pg_get_triggerdef", 1 | 2)
            | ("pg_get_statisticsobjdef_columns" | "pg_get_partkeydef", 1) => no_text(),
            // Of a table that is not partitioned: no rows, see `bind_select`.
            ("pg_partition_ancestors", 1) => BExpr::known(Expr::Const(Value::Null), DataType::Int8),
            ("pg_tablespace_location", 1) => {
                BExpr::known(Expr::Const(Value::Text(String::new())), DataType::Text)
            }
            ("pg_tablespace_size", 1) => {
                let size = self.objects()?.database_size(self.cat);
                BExpr::known(Expr::Const(Value::Int8(size)), DataType::Int8)
            }
            // There are no functions but the built-in ones.
            ("pg_function_is_visible", 1) => BExpr::known(Expr::Const(Value::Null), DataType::Bool),
            ("pg_get_function_result" | "pg_get_function_arguments", 1) => no_text(),
            ("current_schemas", 1) => match args.into_iter().next().map(|a| a.expr) {
                Some(Expr::Const(Value::Bool(implicit))) => BExpr {
                    expr: Expr::Const(Value::Text(
                        if implicit {
                            "{pg_catalog,public}"
                        } else {
                            "{public}"
                        }
                        .to_owned(),
                    )),
                    ty: Ty::Array(DataType::Text),
                },
                _ => {
                    return Err(SqlError::unsupported(
                        "current_schemas() of other than true or false",
                    ));
                }
            },
            ("to_regclass" | "to_regtype" | "to_regnamespace", 1) => {
                let reg = match name {
                    "to_regclass" => Reg::Class,
                    "to_regtype" => Reg::Type,
                    _ => Reg::Namespace,
                };
                let oid = match self.constant_text(name, &args[0])? {
                    Some(text) => self.reg_oid(reg, &text)?,
                    None => None,
                };
                BExpr {
                    expr: Expr::Const(oid.map_or(Value::Null, Value::Int8)),
                    ty: Ty::Reg(self.reg_names(reg)?),
                }
            }
            ("current_setting", 1 | 2) => {
                let missing_ok = matches!(
                    args.get(1).map(|a| &a.expr),
                    Some(Expr::Const(Value::Bool(true)))
                );
                self.reusable = false;
                let setting = match (self.constant_text(name, &args[0])?, self.env) {
                    (Some(setting), Some(env)) => {
                        let now = Current::of(self.txn);
                        match env
                            .session
                            .show(&setting, Some(now), env.db.max_connections())
                        {
                            Ok((_, v)) => Value::Text(v),
                            Err(e) if missing_ok && e.code == code::UNDEFINED_OBJECT => Value::Null,
                            Err(e) => return Err(e),
                        }
                    }
                    _ => Value::Null,
                };
                BExpr::known(Expr::Const(setting), DataType::Text)
            }
            // A reader node replays the writer's WAL, as a standby does.
            ("pg_is_in_recovery", 0) => {
                let reader = self.cat.engine().is_err();
                BExpr::known(Expr::Const(Value::Bool(reader)), DataType::Bool)
            }
            // Every role may connect to the only database.
            ("has_database_privilege", 2 | 3) => {
                BExpr::known(Expr::Const(Value::Bool(true)), DataType::Bool)
            }
            ("pg_database_size", 1) => {
                let size = self.objects()?.database_size(self.cat);
                BExpr::known(Expr::Const(Value::Int8(size)), DataType::Int8)
            }
            ("pg_encoding_to_char", 1) => {
                let values = [(6, Value::Text("UTF8".to_owned()))].into();
                let from = Lookup {
                    name: "pg_encoding_to_char",
                    values,
                    missing: Missing::Null,
                };
                let arg = args.into_iter().next().unwrap_or_else(no_text);
                BExpr::known(from.of(int8(arg)?), DataType::Text)
            }
            ("pg_get_indexdef", 1 | 3) => {
                let from = self.objects()?.index_defs(n == 1);
                let mut args = args.into_iter();
                let int8 = |b: Option<BExpr>| int8(b.unwrap_or_else(no_text));
                let (oid, column) = (int8(args.next())?, args.next());
                let binary = |op, l, r| Expr::Binary {
                    op,
                    l: Box::new(l),
                    r: Box::new(r),
                };
                let shift = Expr::Const(Value::Int8(1 << 16));
                let mut key = binary(BinOp::Mul, oid, shift);
                if column.is_some() {
                    key = binary(BinOp::Add, key, int8(column)?);
                }
                BExpr::known(from.of(key), DataType::Text)
            }
            (
                "pg_get_userbyid"
                | "pg_table_is_visible"
                | "pg_type_is_visible"
                | "pg_relation_is_publishable"
                | "pg_relation_size"
                | "pg_table_size"
                | "pg_indexes_size"
                | "pg_total_relation_size",
                1,
            )
            | ("pg_get_constraintdef" | "pg_get_viewdef", 1 | 2) => {
                let Some(from) = self.objects()?.lookup(name, self.cat) else {
                    return Err(SqlError::internal("lookup function"));
                };
                let ty = match name {
                    n if n.contains("_is_") => DataType::Bool,
                    n if n.ends_with("_size") => DataType::Int8,
                    _ => DataType::Text,
                };
                // A size is mostly asked for by name.
                let arg = args.into_iter().next().unwrap_or_else(no_text);
                let arg = match literal_text(&arg) {
                    Some(s) if s.parse::<u32>().is_err() => {
                        self.bind_cast(arg, &ast::DataType::Regclass)?
                    }
                    _ => arg,
                };
                BExpr::known(from.of(int8(arg)?), ty)
            }
            _ => return Ok(Err(args)),
        };
        Ok(Ok(found))
    }

    /// A function in FROM: `None` if `f` is not one.
    pub(super) fn bind_table_function(
        &mut self,
        f: &ast::TableFactor,
    ) -> Result<Option<(Plan, Scope)>> {
        use ast::TableFactor as F;
        let expressions = |args: &[ast::FunctionArg]| {
            args.iter()
                .map(|a| match a {
                    ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(e)) => Ok(e.clone()),
                    _ => Err(SqlError::unsupported(format!("FROM item {f}"))),
                })
                .collect::<Result<Vec<_>>>()
        };
        let (name, args, alias) = match f {
            F::Table {
                name,
                alias,
                args: Some(args),
                with_ordinality: false,
                ..
            } => (function_name(name)?, expressions(&args.args)?, alias),
            F::Function {
                name,
                args,
                with_ordinality: false,
                alias,
                ..
            } => (function_name(name)?, expressions(args)?, alias),
            F::UNNEST {
                alias,
                array_exprs,
                with_offset: false,
                with_ordinality: false,
                ..
            } => ("unnest".to_owned(), array_exprs.clone(), alias),
            _ => return Ok(None),
        };
        // Columns of other FROM items are not visible (LATERAL).
        let args = args
            .iter()
            .map(|e| self.bind_expr(e, &Scope::default(), Clause::Values))
            .collect::<Result<Vec<_>>>()?;
        let (func, ty, args) = match (name.as_str(), args.len()) {
            ("generate_series", 2 | 3) => {
                let tys: Vec<&Ty> = args.iter().map(|a| &a.ty).collect();
                let ty = match common_type(&tys, "generate_series")? {
                    Ty::Known(DataType::Int8) => DataType::Int8,
                    Ty::Known(DataType::Int2 | DataType::Int4) => DataType::Int4,
                    _ if tys.iter().all(|t| matches!(t, Ty::Unknown)) => DataType::Int4,
                    t => {
                        return Err(SqlError::unsupported(format!(
                            "generate_series of type {}",
                            t.name()
                        )));
                    }
                };
                let args = args.into_iter().map(|a| coerce(a, ty, Coercion::Implicit));
                (TableFunc::Series, ty, args.collect::<Result<Vec<_>>>()?)
            }
            ("unnest", 1) => {
                let mut args = args;
                let array = args.swap_remove(0);
                let ty = match &array.ty {
                    Ty::Array(t) => *t,
                    Ty::Known(DataType::Text) | Ty::Unknown => DataType::Text,
                    t => {
                        return Err(err(
                            code::UNDEFINED_FUNCTION,
                            format!("function unnest({}) does not exist", t.name()),
                        ));
                    }
                };
                let array = coerce(array, DataType::Text, Coercion::Implicit)?;
                (TableFunc::Unnest(ty), ty, vec![array])
            }
            _ => {
                return Err(SqlError::unsupported(format!(
                    "function {name}() with {} arguments in FROM",
                    args.len()
                )));
            }
        };
        // The alias names the only column too.
        let column = alias.as_ref().map_or(name.clone(), |a| ident(&a.name));
        let (label, names) = aliased(&name, vec![column], alias.as_ref())?;
        let scope = scope_of(&label, names.into_iter().map(|n| (n, ty)));
        Ok(Some((Plan::Function { func, args }, scope)))
    }
}

/// Whether the select list is a call of pg_partition_ancestors(), which
/// returns no rows as there are no partitions.
pub(super) fn selects_no_rows(items: &[ast::SelectItem]) -> bool {
    items.iter().any(|i| match i {
        ast::SelectItem::UnnamedExpr(ast::Expr::Function(f))
        | ast::SelectItem::ExprWithAlias {
            expr: ast::Expr::Function(f),
            ..
        } => function_name(&f.name).is_ok_and(|n| n == "pg_partition_ancestors"),
        _ => false,
    })
}

/// `x IN (items)`.
pub(super) fn in_list(x: BExpr, items: Vec<BExpr>, negated: bool) -> Result<BExpr> {
    let mut tys = vec![&x.ty];
    tys.extend(items.iter().map(|i| &i.ty));
    let ct = common_type(&tys, "IN")?;
    let ty = comparison_type(ct)?;
    Ok(BExpr::known(
        Expr::InList {
            arg: Box::new(coerce(x, ty, Coercion::Implicit)?),
            list: items
                .into_iter()
                .map(|i| coerce(i, ty, Coercion::Implicit))
                .collect::<Result<_>>()?,
            negated,
        },
        DataType::Bool,
    ))
}

/// The type a value of `t` is computed with.
pub(super) fn plain_ty(t: &Ty) -> Ty {
    match t {
        Ty::Array(_) => Ty::Known(DataType::Text),
        Ty::Reg(_) => Ty::Known(DataType::Int8),
        t => t.clone(),
    }
}

/// `a || b` where one of them is an array.
pub(super) fn concat_arrays(l: BExpr, r: BExpr) -> Result<BExpr> {
    let element = match (&l.ty, &r.ty) {
        (Ty::Array(t), _) | (_, Ty::Array(t)) => *t,
        _ => DataType::Text,
    };
    let args = vec![
        coerce(l, DataType::Text, Coercion::Implicit)?,
        coerce(r, DataType::Text, Coercion::Implicit)?,
    ];
    let func = Func::ArrayCat;
    Ok(BExpr {
        expr: Expr::Func { func, args },
        ty: Ty::Array(element),
    })
}
