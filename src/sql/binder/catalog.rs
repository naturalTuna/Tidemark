//! Binding what queries over the system catalogs use: the views themselves,
//! `x::regclass` and the like, functions that look an oid up, arrays,
//! and functions in FROM.

use super::*;
use crate::sql::arrays;
use crate::sql::expr::{Lookup, Missing};
use crate::sql::infoschema;
use crate::sql::params;
use crate::sql::pgcatalog::{self, Objects};
use crate::sql::plan::{SetCall, TableFunc};
use crate::sql::planner;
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
    match (builtin_name(n), n.0.as_slice()) {
        (Some(i), _) => Ok(ident(i)),
        (
            None,
            [
                ast::ObjectNamePart::Identifier(s),
                ast::ObjectNamePart::Identifier(i),
            ],
        ) if ident(s) == "information_schema" && ident(i) == "_pg_expandarray" => Ok(ident(i)),
        (None, _) => object_name(n),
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
                    CastTo::Type(t) => Ok(CastTo::Type(array_of(t))),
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
pub(super) fn no_text() -> BExpr {
    BExpr::known(Expr::Const(Value::Null), DataType::Text)
}

/// The value of a string literal.
pub(super) fn literal_text(b: &BExpr) -> Option<&str> {
    match (&b.expr, &b.ty) {
        (Expr::Const(Value::Text(s)), Ty::Unknown | Ty::Known(DataType::Text)) => Some(s),
        _ => None,
    }
}

impl Binder<'_> {
    /// The text a function needs when the query is bound: of a literal, or
    /// of a parameter, whose value the plan then holds.
    pub(super) fn constant_text(&mut self, function: &str, b: &BExpr) -> Result<Option<String>> {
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
    pub(super) fn objects(&mut self) -> Result<Arc<Objects>> {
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
            names: HashMap::new(),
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
            CastTo::Type(t) => {
                let oids =
                    matches!(t, DataType::Array(_)) && to.to_string().eq_ignore_ascii_case("oid[]");
                self.oid_arrays |= oids;
                if let (Expr::Param(i), Ty::Unknown, true) = (&b.expr, &b.ty, oids) {
                    // asyncpg asks about types with `$1::oid[]`, and would
                    // ask about any other array type first, without end.
                    self.param_oids.push((*i, params::OID_ARRAY));
                } else if let (Expr::Param(i), Ty::Unknown) = (&b.expr, &b.ty) {
                    // The plan does not say if what reads it is left out.
                    self.param_casts.push((*i, t.oid()));
                }
                return Ok(BExpr::known(coerce(b, t, Coercion::Explicit)?, t));
            }
            CastTo::Reg(r) => r,
        };
        let given = match (&b.expr, &b.ty) {
            (Expr::Param(_), Ty::Unknown | Ty::Known(DataType::Text | DataType::Varchar(_)))
                if self.params.is_some() =>
            {
                self.constant_text("regclass", &b)?
            }
            _ => literal_text(&b).map(str::to_owned),
        };
        let expr = match (given.as_deref(), &b.ty) {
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
            // Another name for each row, or a parameter without its value.
            (_, Ty::Unknown | Ty::Known(DataType::Text | DataType::Varchar(_)))
                if reg == Reg::Class =>
            {
                self.reusable = false;
                let name = coerce(b, DataType::Text, Coercion::Implicit)?;
                self.objects()?.class_oids().of(name)
            }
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

    /// `x op ANY (array)` or, if `all`, `x op ALL (array)`.
    pub(super) fn bind_any(
        &mut self,
        left: &ast::Expr,
        op: &ast::BinaryOperator,
        right: &ast::Expr,
        all: bool,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let comparisons = [
            ("=", BinOp::Eq),
            ("<>", BinOp::NotEq),
            ("<", BinOp::Lt),
            ("<=", BinOp::LtEq),
            (">", BinOp::Gt),
            (">=", BinOp::GtEq),
        ];
        let Some((symbol, op)) = comparisons.into_iter().find(|(s, _)| is_operator(op, s)) else {
            return Err(SqlError::unsupported(format!("{op} ANY/ALL (array)")));
        };
        let no_operator = |l: DataType, r: DataType| {
            err(
                code::UNDEFINED_FUNCTION,
                format!("operator does not exist: {l} {symbol} {r}"),
            )
        };
        // Equal to one, or different from all: IN and NOT IN.
        let list = matches!((op, all), (BinOp::Eq, false) | (BinOp::NotEq, true));
        let mut right = right;
        while let ast::Expr::Nested(e) = right {
            right = e;
        }
        let array = match right {
            ast::Expr::Subquery(q) if list => {
                let e = ast::Expr::In {
                    expr: Box::new(left.clone()),
                    target: ast::InTarget::Subquery(q.clone()),
                    negated: all,
                    global: false,
                };
                return self.bind_expr(&e, scope, clause);
            }
            ast::Expr::Array(a) if list && !a.elem.is_empty() => {
                let x = self.bind_expr(left, scope, clause)?;
                let items = (a.elem.iter())
                    .map(|e| self.bind_expr(e, scope, clause))
                    .collect::<Result<Vec<_>>>()?;
                let tys: Vec<&Ty> = items.iter().map(|i| &i.ty).collect();
                let elem = known(&common_type(&tys, "ARRAY")?)?;
                if let Ty::Known(t) = plain_ty(&x.ty)
                    && operand_type(t, elem).is_none()
                {
                    return Err(no_operator(t, elem));
                }
                return in_list(x, items, all);
            }
            _ => None,
        };
        let x = self.bind_expr(left, scope, clause)?;
        let array = match (array, right) {
            (Some(a), _) => a,
            (None, ast::Expr::Subquery(q)) => self.bind_array_subquery(q, scope, clause)?,
            (None, e) => self.bind_expr(e, scope, clause)?,
        };
        // An oid, not its name.
        let x = BExpr {
            ty: plain_ty(&x.ty),
            expr: x.expr,
        };
        let ty = match (&x.ty, &array.ty) {
            (t, Ty::Unknown) => comparison_type(t.clone())?,
            (Ty::Unknown, Ty::Known(DataType::Array(e))) => comparison_type(Ty::Known(e.ty()))?,
            (Ty::Known(t), Ty::Known(DataType::Array(e))) => {
                let Some(ty) = operand_type(*t, e.ty()) else {
                    return Err(no_operator(*t, e.ty()));
                };
                comparison_type(Ty::Known(ty))?
            }
            _ => {
                return Err(err(
                    code::WRONG_OBJECT_TYPE,
                    "op ANY/ALL (array) requires array on right side",
                ));
            }
        };
        let Some(elem) = Elem::new(ty) else {
            return Err(SqlError::unsupported("an array of more than one dimension"));
        };
        let array = match array.ty {
            // A vector is compared as it is.
            Ty::Known(DataType::Array(e)) if e.ty() == ty => array.expr,
            _ => coerce(array, DataType::Array(elem), Coercion::Implicit)?,
        };
        match array {
            // A list, which an index serves.
            Expr::Const(Value::Array(a)) if list && !a.items.is_empty() => {
                let items = a.items.into_iter();
                let items = items.map(|v| BExpr::known(Expr::Const(v), ty)).collect();
                in_list(x, items, all)
            }
            array => {
                let func = if all { Func::All(op) } else { Func::Any(op) };
                let args = vec![coerce(x, ty, Coercion::Implicit)?, array];
                Ok(BExpr::known(Expr::Func { func, args }, DataType::Bool))
            }
        }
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
        if let [ast::AccessExpr::Dot(ast::Expr::Identifier(field))] = chain {
            return self.bind_field(root, field, scope, clause);
        }
        let Some((ast::AccessExpr::Subscript(subscript), names)) = chain.split_last() else {
            return Err(other());
        };
        if let [.., ast::AccessExpr::Subscript(_)] = names {
            let value = self.bind_subscript(root, names, scope, clause)?;
            let (Ty::Known(DataType::Jsonb), ast::Subscript::Index { index }) =
                (&value.ty, subscript)
            else {
                return Err(other());
            };
            let at = self.bind_expr(index, scope, clause)?;
            return super::json::subscript(value.expr, at);
        }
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
        if array.ty == Ty::Known(DataType::Jsonb) {
            let ast::Subscript::Index { index } = subscript else {
                return Err(err(
                    code::DATATYPE_MISMATCH,
                    "jsonb subscript does not support slices",
                ));
            };
            let at = self.bind_expr(index, scope, clause)?;
            return super::json::subscript(array.expr, at);
        }
        let Ty::Known(ty @ DataType::Array(elem)) = array.ty else {
            let t = match array.ty {
                Ty::Known(DataType::Varchar(_)) => DataType::Varchar(None).to_string(),
                Ty::Known(DataType::Numeric(_)) => NUMERIC.to_string(),
                t => t.name(),
            };
            return Err(err(
                code::DATATYPE_MISMATCH,
                format!("cannot subscript type {t} because it does not support subscripting"),
            ));
        };
        let mut int = |e: &ast::Expr| {
            let e = self.bind_expr(e, scope, clause)?;
            coerce(e, DataType::Int4, Coercion::Assignment)
        };
        let (func, args, ty) = match subscript {
            ast::Subscript::Index { index } => {
                (Func::ArrayItem, vec![array.expr, int(index)?], elem.ty())
            }
            ast::Subscript::Slice {
                lower_bound,
                upper_bound,
                stride: None,
            } => {
                let mut bound = |e: &Option<ast::Expr>| match e {
                    Some(e) => int(e),
                    None => Ok(Expr::Const(Value::Bool(false))),
                };
                let args = vec![array.expr, bound(lower_bound)?, bound(upper_bound)?];
                // A slice of a vector is an array.
                let ty = Elem::new(elem.ty()).map_or(ty, DataType::Array);
                (Func::ArraySlice, args, ty)
            }
            _ => return Err(other()),
        };
        Ok(BExpr::known(Expr::Func { func, args }, ty))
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
        if items.is_empty() {
            return Err(err(
                code::INDETERMINATE_DATATYPE,
                "cannot determine type of empty array",
            ));
        }
        let tys: Vec<&Ty> = items.iter().map(|i| &i.ty).collect();
        let ty = known(&common_type(&tys, "ARRAY")?)?;
        let array = array_type(ty)?;
        let args = items
            .into_iter()
            .map(|i| coerce(i, ty, Coercion::Implicit))
            .collect::<Result<Vec<_>>>()?;
        let mut expr = Expr::Func {
            func: Func::ArrayOf,
            args,
        };
        if expr.is_constant() && self.params.is_none() {
            expr = Expr::Const(expr.eval(&[])?);
        }
        Ok(BExpr::known(expr, array))
    }

    /// `ARRAY(SELECT ...)`.
    pub(super) fn bind_array_subquery(
        &mut self,
        q: &ast::Query,
        scope: &Scope,
        clause: Clause,
    ) -> Result<BExpr> {
        let (plan, ty, params) = self.bind_column_subquery(q, scope, clause, false)?;
        let sub = SubPlan {
            plan,
            kind: SubKind::Array,
            params,
            result: None,
        };
        Ok(BExpr::known(Expr::SubPlan(Box::new(sub)), array_type(ty)?))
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
                Some(Expr::Const(Value::Bool(implicit))) => {
                    let names: &[&str] = match implicit {
                        true => &["pg_catalog", "public"],
                        false => &["public"],
                    };
                    let names = names.iter().map(|n| pgcatalog::text(n)).collect();
                    BExpr::known(
                        Expr::Const(arrays::value(names)),
                        DataType::Array(Elem::TEXT),
                    )
                }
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
                    names: HashMap::new(),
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
            _ => {
                return match self.acting_function(name, args)? {
                    Ok(b) => Ok(Ok(b)),
                    Err(args) => match array_function(name, args)? {
                        Ok(b) => Ok(Ok(b)),
                        Err(args) => super::json::function(name, args),
                    },
                };
            }
        };
        Ok(Ok(found))
    }

    /// A function in FROM: `None` if `f` is not one. `left` is what its
    /// arguments may use of the FROM items before it.
    pub(super) fn bind_table_function(
        &mut self,
        f: &ast::TableFactor,
        left: &Scope,
    ) -> Result<Option<TableCall>> {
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
        let unsupported =
            |n| SqlError::unsupported(format!("function {name}() with {n} arguments in FROM"));
        if name == "_pg_expandarray" {
            return Err(unsupported(args.len()));
        }
        let bound = args
            .iter()
            .map(|e| self.bind_expr(e, left, Clause::FromFunction))
            .collect::<Result<Vec<_>>>()?;
        let Some((func, ty, args)) = super::sets::set_call(&name, bound)? else {
            return Err(unsupported(args.len()));
        };
        let ty = known(&ty)?;
        let (columns, types) = match func.width() {
            2 => (
                vec!["key".to_owned(), "value".to_owned()],
                vec![DataType::Text, ty],
            ),
            // The alias names the only column too, but for the functions
            // whose column has a name.
            _ => {
                let named = func.column();
                let alias = alias.as_ref().map(|a| ident(&a.name));
                let column = named.map(str::to_owned).or(alias);
                (vec![column.unwrap_or_else(|| name.clone())], vec![ty])
            }
        };
        let (label, names) = aliased(&name, columns, alias.as_ref())?;
        let mut scope = scope_of(&label, names.into_iter().zip(types));
        if let [column] = scope.cols.as_mut_slice() {
            column.scalar = true;
        }
        Ok(Some(TableCall { func, args, scope }))
    }

    /// Joins to `plan` the rows a function makes of each of its rows.
    pub(super) fn join_lateral(
        &mut self,
        plan: Plan,
        scope: Scope,
        call: TableCall,
        how: &ast::JoinOperator,
    ) -> Result<(Plan, Scope)> {
        use ast::JoinConstraint as C;
        use ast::JoinOperator as J;
        let (outer, on) = match how {
            J::CrossJoin(C::None) => (false, None),
            J::Join(C::On(e)) | J::Inner(C::On(e)) => (false, Some(e)),
            J::Left(C::On(e)) | J::LeftOuter(C::On(e)) => (true, Some(e)),
            _ => {
                return Err(SqlError::unsupported(
                    "this join with a function of other FROM items",
                ));
            }
        };
        let (plan, scope) = call.over(plan, scope, outer)?;
        let on = match on {
            Some(e) => Some(self.bind_bool(e, &scope, Clause::On)?),
            None => None,
        };
        let plan = match on {
            None | Some(Expr::Const(Value::Bool(true))) => plan,
            Some(_) if outer => {
                return Err(SqlError::unsupported(
                    "LEFT JOIN of a function of other FROM items ON anything but true",
                ));
            }
            Some(pred) => Plan::Filter {
                input: Box::new(plan),
                pred,
            },
        };
        Ok((plan, scope))
    }
}

/// A function in FROM.
pub(super) struct TableCall {
    func: TableFunc,
    args: Vec<Expr>,
    scope: Scope,
}

impl TableCall {
    /// Whether it uses columns of the FROM items before it.
    pub(super) fn is_lateral(&self) -> bool {
        self.args.iter().any(|a| planner::column_span(a).is_some())
    }

    /// As a FROM item that uses no others.
    pub(super) fn alone(self) -> (Plan, Scope) {
        let (func, args) = (self.func, self.args);
        (Plan::Function { func, args }, self.scope)
    }

    /// Its rows for each row of `plan`, whose columns are `scope`. `outer`:
    /// a row for which there are none stays, with NULLs.
    pub(super) fn over(self, plan: Plan, scope: Scope, outer: bool) -> Result<(Plan, Scope)> {
        let scope = merge_scopes(scope, plan.width(), self.scope)?;
        let (func, args) = (self.func, self.args);
        let plan = Plan::ProjectSet {
            input: Box::new(plan),
            calls: vec![SetCall { func, args }],
            outer,
        };
        Ok((plan, scope))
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
        Ty::Reg(_) => Ty::Known(DataType::Int8),
        t => t.clone(),
    }
}

/// The type of arrays of `ty`, which is not one.
fn array_type(ty: DataType) -> Result<DataType> {
    Elem::new(plain(ty))
        .map(|e| DataType::Array(e.without_typmod()))
        .ok_or_else(|| SqlError::unsupported("an array of more than one dimension"))
}

/// `ARRAY[]` as the operand of a cast to an array type, which gives it its
/// type.
pub(super) fn empty_array(e: &ast::Expr, to: &ast::DataType) -> Option<BExpr> {
    let mut e = e;
    while let ast::Expr::Nested(inner) = e {
        e = inner;
    }
    let ast::Expr::Array(a) = e else {
        return None;
    };
    match CastTo::of(to).ok()? {
        CastTo::Type(ty @ DataType::Array(_)) if a.elem.is_empty() => {
            Some(BExpr::known(Expr::Const(arrays::value(Vec::new())), ty))
        }
        _ => None,
    }
}

/// `a || b` where one of them is an array: of arrays, or of an array and an
/// element.
pub(super) fn concat_arrays(l: BExpr, r: BExpr) -> Result<BExpr> {
    let array = |b: &BExpr| matches!(b.ty, Ty::Known(DataType::Array(_)) | Ty::Unknown);
    let name = match (array(&l), array(&r)) {
        (true, true) => "array_cat",
        (true, false) => "array_append",
        _ => "array_prepend",
    };
    let types = (l.ty.name(), r.ty.name());
    array_function(name, vec![l, r])?.map_err(|_| {
        err(
            code::UNDEFINED_FUNCTION,
            format!("operator does not exist: {} || {}", types.0, types.1),
        )
    })
}

/// `l @> r`, `l <@ r` and `l && r`.
pub(super) fn array_operator(func: Func, symbol: &str, l: BExpr, r: BExpr) -> Result<BExpr> {
    let ty = match (&l.ty, &r.ty) {
        (Ty::Known(t @ DataType::Array(_)), Ty::Unknown)
        | (Ty::Unknown, Ty::Known(t @ DataType::Array(_))) => Some(plain(*t)),
        (Ty::Known(a @ DataType::Array(_)), Ty::Known(b @ DataType::Array(_))) => {
            operand_type(*a, *b)
        }
        _ => None,
    };
    let Some(ty) = ty else {
        return Err(err(
            code::UNDEFINED_FUNCTION,
            format!(
                "operator does not exist: {} {symbol} {}",
                l.ty.name(),
                r.ty.name()
            ),
        ));
    };
    let mut args = vec![
        coerce(l, ty, Coercion::Implicit)?,
        coerce(r, ty, Coercion::Implicit)?,
    ];
    if symbol == "<@" {
        args.reverse();
    }
    Ok(BExpr::known(Expr::Func { func, args }, DataType::Bool))
}

/// The functions of arrays of any type: arguments and result, as `a` for an
/// array, `e` for one of its elements, `i` for integer, `d` for integer[],
/// `t` for text and `b` for boolean.
const ARRAY_FUNCTIONS: [(&str, &str, char, Func); 25] = [
    ("array_append", "ae", 'a', Func::ArrayAppend),
    ("array_cat", "aa", 'a', Func::ArrayCat),
    ("array_dims", "a", 't', Func::ArrayDims),
    ("array_fill", "ed", 'a', Func::ArrayFill),
    ("array_fill", "edd", 'a', Func::ArrayFill),
    ("array_length", "ai", 'i', Func::ArrayLength),
    ("array_lower", "ai", 'i', Func::ArrayLower),
    ("array_ndims", "a", 'i', Func::ArrayNdims),
    ("array_position", "ae", 'i', Func::ArrayPosition),
    ("array_position", "aei", 'i', Func::ArrayPosition),
    ("array_positions", "ae", 'd', Func::ArrayPositions),
    ("array_prepend", "ea", 'a', Func::ArrayPrepend),
    ("array_remove", "ae", 'a', Func::ArrayRemove),
    ("array_replace", "aee", 'a', Func::ArrayReplace),
    ("array_reverse", "a", 'a', Func::ArrayReverse),
    ("array_sort", "a", 'a', Func::ArraySort),
    ("array_sort", "ab", 'a', Func::ArraySort),
    ("array_sort", "abb", 'a', Func::ArraySort),
    ("array_to_string", "at", 't', Func::ArrayToString),
    ("array_to_string", "att", 't', Func::ArrayToString),
    ("array_upper", "ai", 'i', Func::ArrayUpper),
    ("arraycontains", "aa", 'b', Func::ArrayContains),
    ("arrayoverlap", "aa", 'b', Func::ArrayOverlap),
    ("cardinality", "a", 'i', Func::Cardinality),
    ("trim_array", "ai", 'a', Func::TrimArray),
];

/// A call of one of [`ARRAY_FUNCTIONS`]; gives the arguments back if there
/// is none for them.
fn array_function(name: &str, args: Vec<BExpr>) -> Result<std::result::Result<BExpr, Vec<BExpr>>> {
    let found =
        (ARRAY_FUNCTIONS.iter()).find(|(n, takes, ..)| *n == name && takes.len() == args.len());
    let Some(&(_, takes, gives, func)) = found else {
        return Ok(Err(args));
    };
    // What the arrays and the elements given have in common.
    let mut tys = Vec::new();
    for (a, takes) in args.iter().zip(takes.chars()) {
        match (takes, &a.ty) {
            ('a', Ty::Known(DataType::Array(e))) => tys.push(Ty::Known(e.ty())),
            ('a', Ty::Known(_) | Ty::Reg(_)) => return Ok(Err(args)),
            ('e', t @ (Ty::Known(_) | Ty::Reg(_))) => tys.push(plain_ty(t)),
            _ => {}
        }
    }
    if tys.is_empty() {
        return Err(err(
            code::DATATYPE_MISMATCH,
            "could not determine polymorphic type because input has type unknown",
        ));
    }
    let Ok(ty) = common_type(&tys.iter().collect::<Vec<_>>(), name) else {
        return Ok(Err(args));
    };
    let ty = known(&ty)?;
    let array = array_type(ty)?;
    let of = |c| match c {
        'a' => array,
        'e' => ty,
        'i' => DataType::Int4,
        'd' => DataType::Array(Elem::INT4),
        'b' => DataType::Bool,
        _ => DataType::Text,
    };
    let args = args
        .into_iter()
        .zip(takes.chars())
        .map(|(a, c)| coerce(a, of(c), Coercion::Implicit))
        .collect::<Result<_>>()?;
    Ok(Ok(BExpr::known(Expr::Func { func, args }, of(gives))))
}
