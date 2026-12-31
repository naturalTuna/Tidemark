//! Binding of window functions. A call is bound to `Column(WIN_MARK + i)`
//! while its select is bound; [`Binder::window_plan`] then builds the
//! window nodes above the aggregation and puts the real columns in.

use sqlparser::ast;

use super::{
    AggArgs, BExpr, Binder, Clause, Scope, Ty, code, coerce, common_type, err, ident, known, plain,
};
use crate::sql::binder::Coercion;
use crate::sql::error::{Result, SqlError};
use crate::sql::expr::Expr;
use crate::sql::plan::{Frame, FrameBound, Plan, SortKey, WindowCall, WindowFunc};
use crate::types::DataType;

/// References to window calls (above the marks of the aggregates).
pub(super) const WIN_MARK: usize = 1 << 41;

/// PARTITION BY and ORDER BY of a call.
#[derive(Debug, Clone, PartialEq)]
struct Definition {
    partition: Vec<Expr>,
    order: Vec<SortKey>,
}

/// An entry of the WINDOW clause.
#[derive(Debug)]
struct Named {
    name: String,
    def: Definition,
    frame: Option<Frame>,
}

impl Definition {
    /// The order its rows must come in.
    fn sort_keys(&self) -> Vec<SortKey> {
        let by_partition = self.partition.iter().map(|e| SortKey {
            expr: e.clone(),
            desc: false,
            nulls_first: false,
        });
        by_partition.chain(self.order.iter().cloned()).collect()
    }
}

/// What is being bound inside a window call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inside {
    Arguments,
    Definition,
}

/// The window calls of the select being bound.
#[derive(Debug, Default)]
pub(super) struct Windows {
    calls: Vec<(Definition, WindowCall)>,
    /// The WINDOW clause.
    named: Vec<Named>,
    inside: Option<Inside>,
}

impl Windows {
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }
}

/// Whether `name` is a function that needs an OVER clause.
pub(super) fn is_window_function(name: &str) -> bool {
    matches!(
        name,
        "row_number"
            | "rank"
            | "dense_rank"
            | "percent_rank"
            | "cume_dist"
            | "ntile"
            | "lag"
            | "lead"
            | "first_value"
            | "last_value"
            | "nth_value"
    )
}

impl Binder<'_> {
    /// Binds a function call with OVER; `call` binds the function and its
    /// arguments.
    pub(super) fn bind_window(
        &mut self,
        over: &ast::WindowType,
        scope: &Scope,
        clause: Clause,
        call: impl FnOnce(&mut Self) -> Result<WindowCall>,
    ) -> Result<BExpr> {
        if self.in_agg {
            return Err(err(
                code::GROUPING_ERROR,
                "aggregate function calls cannot contain window function calls",
            ));
        }
        match self.windows.inside {
            Some(Inside::Arguments) => {
                return Err(err(
                    code::WINDOWING_ERROR,
                    "window function calls cannot be nested",
                ));
            }
            Some(Inside::Definition) => {
                return Err(err(
                    code::WINDOWING_ERROR,
                    "window functions are not allowed in window definitions",
                ));
            }
            None => {}
        }
        if clause != Clause::Select {
            return Err(err(
                code::WINDOWING_ERROR,
                format!("window functions are not allowed in {}", clause.name()),
            ));
        }
        self.windows.inside = Some(Inside::Arguments);
        let call = call(self);
        self.windows.inside = Some(Inside::Definition);
        let def = call.and_then(|c| Ok((self.window_definition(over, scope)?, c)));
        self.windows.inside = None;
        let ((def, frame), mut call) = def?;
        // Only these look at the frame.
        if matches!(
            call.func,
            WindowFunc::Agg(_)
                | WindowFunc::FirstValue
                | WindowFunc::LastValue
                | WindowFunc::NthValue
        ) {
            call.frame = frame.unwrap_or_default();
        }
        let def = (def, call);
        let ty = def.1.ty;
        let calls = &mut self.windows.calls;
        let i = match calls.iter().position(|c| *c == def) {
            Some(i) => i,
            None => {
                calls.push(def);
                calls.len() - 1
            }
        };
        Ok(BExpr::known(Expr::Column(WIN_MARK + i), ty))
    }

    /// An aggregate over the row's window frame.
    pub(super) fn window_agg_call(
        &mut self,
        name: &str,
        a: &AggArgs<'_>,
        scope: &Scope,
    ) -> Result<WindowCall> {
        if a.distinct {
            return Err(SqlError::unsupported("DISTINCT for window functions"));
        }
        if !a.order.is_empty() {
            return Err(SqlError::unsupported(
                "aggregate ORDER BY for window functions",
            ));
        }
        if name == "array_agg" || name.starts_with("json") {
            return Err(SqlError::unsupported(format!(
                "{name} as a window function"
            )));
        }
        let (call, _) = self.agg_call(name, a, scope, false)?;
        Ok(WindowCall {
            ty: call.ty,
            func: WindowFunc::Agg(Box::new(call)),
            args: Vec::new(),
            frame: Frame::default(),
        })
    }

    /// A window function and its arguments.
    pub(super) fn window_call(
        &mut self,
        name: &str,
        args: &[&ast::Expr],
        scope: &Scope,
    ) -> Result<WindowCall> {
        let sets = self.sets.len();
        let args = args
            .iter()
            .map(|a| self.bind_expr(a, scope, Clause::Select))
            .collect::<Result<Vec<_>>>()?;
        self.no_sets_since(sets, "window function arguments")?;
        let tys: Vec<String> = args.iter().map(|a| a.ty.name()).collect();
        let no_func = || {
            err(
                code::UNDEFINED_FUNCTION,
                format!("function {name}({}) does not exist", tys.join(", ")),
            )
        };
        let int4 = |b: BExpr| match b.ty {
            Ty::Known(DataType::Int2 | DataType::Int4) | Ty::Unknown => {
                coerce(b, DataType::Int4, Coercion::Implicit)
            }
            _ => Err(no_func()),
        };
        let func = match name {
            "row_number" => WindowFunc::RowNumber,
            "rank" => WindowFunc::Rank,
            "dense_rank" => WindowFunc::DenseRank,
            "percent_rank" => WindowFunc::PercentRank,
            "cume_dist" => WindowFunc::CumeDist,
            "ntile" => WindowFunc::Ntile,
            "lag" => WindowFunc::Lag,
            "lead" => WindowFunc::Lead,
            "first_value" => WindowFunc::FirstValue,
            "last_value" => WindowFunc::LastValue,
            "nth_value" => WindowFunc::NthValue,
            _ => return Err(no_func()),
        };
        let max = match func {
            WindowFunc::Ntile | WindowFunc::FirstValue | WindowFunc::LastValue => 1,
            WindowFunc::NthValue => 2,
            WindowFunc::Lag | WindowFunc::Lead => 3,
            _ => 0,
        };
        let min = match func {
            WindowFunc::Lag | WindowFunc::Lead => 1,
            _ => max,
        };
        if args.len() < min || args.len() > max {
            return Err(no_func());
        }
        let mut args = args.into_iter();
        let mut bound = Vec::new();
        let ty = match func {
            WindowFunc::Ntile => {
                bound.extend(args.next().map(int4).transpose()?);
                DataType::Int4
            }
            WindowFunc::PercentRank | WindowFunc::CumeDist => DataType::Float8,
            WindowFunc::RowNumber | WindowFunc::Rank | WindowFunc::DenseRank => DataType::Int8,
            _ => {
                let (value, n, default) = (args.next(), args.next(), args.next());
                let value = value.ok_or_else(no_func)?;
                let value_ty = match &default {
                    Some(d) if value.ty == Ty::Unknown => &d.ty,
                    _ => &value.ty,
                };
                if *value_ty == Ty::Unknown {
                    return Err(err(
                        code::DATATYPE_MISMATCH,
                        "could not determine polymorphic type because input has type unknown",
                    ));
                }
                let ty = match &default {
                    Some(d) => common_type(&[&value.ty, &d.ty], name)
                        .and_then(|t| known(&t).map(plain))
                        .map_err(|_| no_func())?,
                    None => plain(known(&value.ty)?),
                };
                bound.push(coerce(value, ty, Coercion::Implicit)?);
                bound.extend(n.map(int4).transpose()?);
                if let Some(d) = default {
                    bound.push(coerce(d, ty, Coercion::Implicit)?);
                }
                ty
            }
        };
        Ok(WindowCall {
            func,
            args: bound,
            frame: Frame::default(),
            ty,
        })
    }

    /// Binds the WINDOW clause of a select.
    pub(super) fn bind_named_windows(
        &mut self,
        named: &[ast::NamedWindowDefinition],
        scope: &Scope,
    ) -> Result<()> {
        for ast::NamedWindowDefinition(name, def) in named {
            let name = ident(name);
            if self.windows.named.iter().any(|w| w.name == name) {
                return Err(err(
                    code::WINDOWING_ERROR,
                    format!("window \"{name}\" is already defined"),
                ));
            }
            let ast::NamedWindowExpr::WindowSpec(spec) = def else {
                return Err(SqlError::unsupported(format!("WINDOW {name} AS {def}")));
            };
            self.windows.inside = Some(Inside::Definition);
            let def = self.window_spec(spec, scope);
            self.windows.inside = None;
            let (def, frame) = def?;
            self.windows.named.push(Named { name, def, frame });
        }
        Ok(())
    }

    fn named_window(&self, name: &ast::Ident) -> Result<(Definition, Option<Frame>)> {
        let name = ident(name);
        match self.windows.named.iter().find(|w| w.name == name) {
            Some(w) => Ok((w.def.clone(), w.frame.clone())),
            None => Err(err(
                code::UNDEFINED_OBJECT,
                format!("window \"{name}\" does not exist"),
            )),
        }
    }

    fn window_definition(
        &mut self,
        over: &ast::WindowType,
        scope: &Scope,
    ) -> Result<(Definition, Option<Frame>)> {
        match over {
            ast::WindowType::WindowSpec(s) => self.window_spec(s, scope),
            ast::WindowType::NamedWindow(n) => self.named_window(n),
        }
    }

    fn window_spec(
        &mut self,
        spec: &ast::WindowSpec,
        scope: &Scope,
    ) -> Result<(Definition, Option<Frame>)> {
        let frame = match &spec.window_frame {
            Some(f) => Some(self.window_frame(f, scope)?),
            None => None,
        };
        let partition = spec
            .partition_by
            .iter()
            .map(|e| {
                let b = self.bind_expr(e, scope, Clause::Select)?;
                let ty = known(&b.ty)?;
                super::json::comparable(ty, "an equality")?;
                coerce(b, ty, Coercion::Implicit)
            })
            .collect::<Result<_>>()?;
        let mut def = Definition {
            partition,
            order: self.agg_order(&spec.order_by, scope)?,
        };
        // A window built on another takes its PARTITION BY and may only
        // add an ORDER BY.
        if let Some(n) = &spec.window_name {
            let (base, base_frame) = self.named_window(n)?;
            let refuse = |what: &str| {
                Err(err(
                    code::WINDOWING_ERROR,
                    format!("cannot {what} window \"{}\"", ident(n)),
                ))
            };
            if !def.partition.is_empty() {
                return refuse("override PARTITION BY clause of");
            }
            if !def.order.is_empty() && !base.order.is_empty() {
                return refuse("override ORDER BY clause of");
            }
            if base_frame.is_some() {
                return Err(err(
                    code::WINDOWING_ERROR,
                    format!(
                        "cannot copy window \"{}\" because it has a frame clause",
                        ident(n)
                    ),
                ));
            }
            def.partition = base.partition;
            if def.order.is_empty() {
                def.order = base.order;
            }
        }
        Ok((def, frame))
    }

    fn window_frame(&mut self, f: &ast::WindowFrame, scope: &Scope) -> Result<Frame> {
        use ast::WindowFrameBound as B;
        let refuse = |m: &str| Err(err(code::WINDOWING_ERROR, m));
        let end = f.end_bound.as_ref().unwrap_or(&B::CurrentRow);
        match (&f.start_bound, end) {
            (B::Following(None), _) => {
                return refuse("frame start cannot be UNBOUNDED FOLLOWING");
            }
            (_, B::Preceding(None)) => return refuse("frame end cannot be UNBOUNDED PRECEDING"),
            (B::CurrentRow, B::Preceding(_)) => {
                return refuse("frame starting from current row cannot have preceding rows");
            }
            (B::Following(_), B::CurrentRow) if f.end_bound.is_none() => {
                return refuse("frame starting from following row cannot end with current row");
            }
            (B::Following(_), B::Preceding(_) | B::CurrentRow) => {
                return refuse("frame starting from following row cannot have preceding rows");
            }
            _ => {}
        }
        let rows = match f.units {
            ast::WindowFrameUnits::Rows => true,
            ast::WindowFrameUnits::Range => false,
            ast::WindowFrameUnits::Groups => {
                return Err(SqlError::unsupported("a window frame in GROUPS mode"));
            }
        };
        let mut bound = |b: &B| {
            Ok(match b {
                B::CurrentRow => FrameBound::CurrentRow,
                B::Preceding(None) | B::Following(None) => FrameBound::Unbounded,
                B::Preceding(Some(_)) | B::Following(Some(_)) if !rows => {
                    return Err(SqlError::unsupported(
                        "a window frame in RANGE mode with offsets",
                    ));
                }
                B::Preceding(Some(e)) => FrameBound::Preceding(self.frame_offset(e, scope)?),
                B::Following(Some(e)) => FrameBound::Following(self.frame_offset(e, scope)?),
            })
        };
        Ok(Frame {
            rows,
            start: bound(&f.start_bound)?,
            end: bound(end)?,
        })
    }

    fn frame_offset(&mut self, e: &ast::Expr, scope: &Scope) -> Result<Expr> {
        let b = self.bind_expr(e, scope, Clause::Frame)?;
        let ty = b.ty.name();
        let e = coerce(b, DataType::Int8, Coercion::Assignment).map_err(|_| {
            err(
                code::DATATYPE_MISMATCH,
                format!("argument of ROWS must be type bigint, not type {ty}"),
            )
        })?;
        let mut columns = false;
        e.walk(&mut |x| columns |= matches!(x, Expr::Column(_)));
        if columns {
            return Err(err(
                code::INVALID_COLUMN_REFERENCE,
                "argument of ROWS must not contain variables",
            ));
        }
        Ok(e)
    }

    /// Puts the window nodes for the calls bound so far above `plan`.
    /// `finish` turns an expression over the select's input row into one
    /// over `plan`'s. Returns the plan and the column of each call.
    pub(super) fn window_plan(
        &mut self,
        mut plan: Plan,
        finish: impl Fn(&Self, &Expr) -> Result<Expr>,
    ) -> Result<(Plan, Vec<usize>)> {
        let calls = std::mem::take(&mut self.windows.calls);
        let mut columns = vec![0; calls.len()];
        // Calls with the same definition share a node.
        let mut nodes: Vec<(Definition, Vec<(usize, WindowCall)>)> = Vec::new();
        for (i, (mut def, mut call)) in calls.into_iter().enumerate() {
            for e in call
                .exprs_mut()
                .chain(&mut def.partition)
                .chain(def.order.iter_mut().map(|k| &mut k.expr))
            {
                *e = finish(self, e)?;
            }
            match nodes.iter_mut().find(|(d, _)| *d == def) {
                Some((_, c)) => c.push((i, call)),
                None => nodes.push((def, vec![(i, call)])),
            }
        }
        // The longest order first: a window whose order is a prefix of it
        // needs no sort of its own.
        nodes.sort_by_key(|(d, _)| std::cmp::Reverse(d.partition.len() + d.order.len()));
        let mut sorted: Vec<SortKey> = Vec::new();
        for (def, calls) in nodes {
            let keys = def.sort_keys();
            if !sorted.starts_with(&keys) {
                plan = Plan::Sort {
                    input: Box::new(plan),
                    keys: keys.clone(),
                    top: None,
                };
                sorted = keys;
            }
            let width = plan.width();
            for (k, (i, _)) in calls.iter().enumerate() {
                columns[*i] = width + k;
            }
            plan = Plan::Window {
                input: Box::new(plan),
                partition: def.partition,
                order: def.order,
                calls: calls.into_iter().map(|(_, c)| c).collect(),
            };
        }
        Ok((plan, columns))
    }
}

/// Replaces the marks of window calls by their columns.
pub(super) fn place(e: &Expr, columns: &[usize]) -> Expr {
    e.map_columns(&|c| match c.checked_sub(WIN_MARK) {
        Some(i) => columns.get(i).copied().unwrap_or(c),
        None => c,
    })
}
