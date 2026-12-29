//! Rule-based planner (DESIGN r11): rewrites the binder's logical plan.
//!
//! 1. Push-down: WHERE and ON conjuncts move as close to the scans as is
//!    valid (through inner joins; into the preserved side of an outer join
//!    only from WHERE, into the nullable side only from ON; neither side of
//!    a full join).
//! 2. Scans whose filter has an equality or range condition on the leading
//!    column(s) of an index, or an IN list on one, become index scans (the whole filter is still
//!    rechecked on each row).
//! 3. Joins with an equality between the two sides become hash joins.

use std::ops::Bound;
use std::sync::Arc;

use super::error::Result;
use super::expr::{BinOp, Expr, SubPlan};
use super::plan::{JoinKind, KeyRange, Plan};
use crate::access::btree::key::{KeyOrder, encode_ordered_key};
use crate::catalog::{CatalogError, IndexInfo, RelationInfo, RowTest};
use crate::types::{DataType, Value};

/// The condition of a partial index: all of the conjuncts.
#[derive(Debug)]
pub struct Predicate(Vec<Expr>);

impl Predicate {
    pub fn new(e: Expr) -> Self {
        let mut all = Vec::new();
        conjuncts(e, &mut all);
        Self(all)
    }

    /// Whether each of the conjuncts is among those of `filter`. (PostgreSQL
    /// also sees that `a > 5` implies `a > 3`.)
    pub fn within(&self, filter: &[&Expr]) -> bool {
        self.0.iter().all(|p| filter.contains(&p))
    }
}

impl RowTest for Predicate {
    fn holds(&self, row: &[Value]) -> std::result::Result<bool, CatalogError> {
        for e in &self.0 {
            let v = e
                .eval(row)
                .map_err(|e| CatalogError::Predicate(Box::new(e)))?;
            if v != Value::Bool(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Whether all rows satisfying the conjuncts `filter` are in the index.
pub fn usable(index: &IndexInfo, filter: &[&Expr]) -> bool {
    match &index.predicate {
        None => true,
        Some(p) => p
            .test()
            .ok()
            .and_then(|t| t.as_any().downcast_ref::<Predicate>())
            .is_some_and(|p| p.within(filter)),
    }
}

/// Supplies the indexes of a table.
pub type IndexLookup<'a> = dyn FnMut(&RelationInfo) -> Result<Vec<IndexInfo>> + 'a;

/// Rewrites `plan` (see the module documentation).
pub fn optimize(plan: Plan, indexes: &mut IndexLookup<'_>) -> Result<Plan> {
    let mut plan = physical(push(plan, Vec::new()), indexes)?;
    plan.for_each_subplan(&mut |sp| optimize_subplan(sp, indexes))?;
    Ok(plan)
}

/// Optimizes the plans of the subqueries in `e` (outside any plan, such
/// as an UPDATE's assignments).
pub fn optimize_expr(e: &mut Expr, indexes: &mut IndexLookup<'_>) -> Result<()> {
    e.for_each_subplan(&mut |sp| optimize_subplan(sp, indexes))
}

fn optimize_subplan(sp: &mut SubPlan, indexes: &mut IndexLookup<'_>) -> Result<()> {
    let placeholder = Plan::Values {
        rows: Vec::new(),
        width: 0,
    };
    let plan = std::mem::replace(&mut sp.plan, placeholder);
    sp.plan = optimize(plan, indexes)?;
    Ok(())
}

/// Splits an AND tree into its conjuncts.
fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::And(l, r) => {
            conjuncts(*l, out);
            conjuncts(*r, out);
        }
        other => out.push(other),
    }
}

/// Splits an AND tree into references to its conjuncts.
pub fn conjunct_refs<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match e {
        Expr::And(l, r) => {
            conjunct_refs(l, out);
            conjunct_refs(r, out);
        }
        other => out.push(other),
    }
}

fn and_all(mut preds: Vec<Expr>) -> Option<Expr> {
    let first = preds.pop()?;
    Some(
        preds
            .into_iter()
            .rev()
            .fold(first, |acc, p| Expr::And(Box::new(p), Box::new(acc))),
    )
}

/// Which input columns an expression reads: (min, max), `None` if none.
fn column_span(e: &Expr) -> Option<(usize, usize)> {
    let mut span: Option<(usize, usize)> = None;
    e.walk(&mut |x| {
        if let Expr::Column(c) = x {
            span = Some(match span {
                None => (*c, *c),
                Some((lo, hi)) => (lo.min(*c), hi.max(*c)),
            });
        }
    });
    span
}

#[derive(PartialEq)]
enum Side {
    Left,
    Right,
    Both,
    Neither,
}

fn side(e: &Expr, left_width: usize) -> Side {
    match column_span(e) {
        None => Side::Neither,
        Some((_, hi)) if hi < left_width => Side::Left,
        Some((lo, _)) if lo >= left_width => Side::Right,
        _ => Side::Both,
    }
}

fn shift_left(e: &Expr, by: usize) -> Expr {
    e.map_columns(&|c| c - by)
}

/// `e` over a projection's output rewritten over its input.
pub(super) fn inline(e: &Expr, exprs: &[Expr]) -> Expr {
    match e {
        Expr::Column(i) => exprs[*i].clone(),
        e => e
            .rebuild(&mut |c| Ok(inline(c, exprs)))
            .unwrap_or_else(|_| e.clone()),
    }
}

fn filtered(plan: Plan, preds: Vec<Expr>) -> Plan {
    match and_all(preds) {
        Some(pred) => Plan::Filter {
            input: Box::new(plan),
            pred,
        },
        None => plan,
    }
}

/// Pushes the conjuncts `preds` (over `plan`'s output) into `plan`.
fn push(plan: Plan, preds: Vec<Expr>) -> Plan {
    // How often a volatile condition is evaluated must not change.
    let (above, mut preds): (Vec<_>, Vec<_>) = preds.into_iter().partition(Expr::is_volatile);
    if !above.is_empty() {
        return filtered(push(plan, preds), above);
    }
    match plan {
        // The conditions stay above expressions they would evaluate again.
        Plan::Project { input, exprs } if exprs.iter().any(Expr::is_volatile) => filtered(
            Plan::Project {
                input: Box::new(push(*input, Vec::new())),
                exprs,
            },
            preds,
        ),
        Plan::Filter { input, pred } => {
            conjuncts(pred, &mut preds);
            push(*input, preds)
        }
        Plan::Scan { table, filter } => {
            let mut all = Vec::new();
            if let Some(f) = filter {
                conjuncts(f, &mut all);
            }
            all.extend(preds);
            Plan::Scan {
                table,
                filter: and_all(all),
            }
        }
        Plan::NestedLoop {
            left,
            right,
            kind,
            on,
        } => {
            let lw = left.width();
            let mut on_preds = Vec::new();
            if let Some(o) = on {
                conjuncts(o, &mut on_preds);
            }
            let (mut to_left, mut to_right, mut keep_on, mut above) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            match kind {
                JoinKind::Inner => {
                    for p in preds.into_iter().chain(on_preds) {
                        match side(&p, lw) {
                            Side::Left => to_left.push(p),
                            Side::Right => to_right.push(shift_left(&p, lw)),
                            Side::Both | Side::Neither => keep_on.push(p),
                        }
                    }
                }
                JoinKind::Left => {
                    for p in preds {
                        match side(&p, lw) {
                            Side::Left => to_left.push(p),
                            _ => above.push(p),
                        }
                    }
                    for p in on_preds {
                        match side(&p, lw) {
                            Side::Right => to_right.push(shift_left(&p, lw)),
                            _ => keep_on.push(p),
                        }
                    }
                }
                JoinKind::Right => {
                    for p in preds {
                        match side(&p, lw) {
                            Side::Right => to_right.push(shift_left(&p, lw)),
                            _ => above.push(p),
                        }
                    }
                    for p in on_preds {
                        match side(&p, lw) {
                            Side::Left => to_left.push(p),
                            _ => keep_on.push(p),
                        }
                    }
                }
                JoinKind::Full => {
                    above = preds;
                    keep_on = on_preds;
                }
            }
            let join = Plan::NestedLoop {
                left: Box::new(push(*left, to_left)),
                right: Box::new(push(*right, to_right)),
                kind,
                on: and_all(keep_on),
            };
            filtered(join, above)
        }
        // A subquery's output: the predicates are rewritten over its input
        // (as PostgreSQL pushes quals into subqueries) so that they reach
        // its scans.
        Plan::Project { input, exprs } => {
            let inner = preds.iter().map(|p| inline(p, &exprs)).collect();
            Plan::Project {
                input: Box::new(push(*input, inner)),
                exprs,
            }
        }
        Plan::Aggregate {
            input,
            group_by,
            aggs,
        } => filtered(
            Plan::Aggregate {
                input: Box::new(push(*input, Vec::new())),
                group_by,
                aggs,
            },
            preds,
        ),
        // A row's copies all pass or all fail, so filtering either side
        // first keeps the counts; the right side filtered too is less to
        // hash.
        Plan::SetOp {
            left,
            right,
            except,
            all,
        } => Plan::SetOp {
            left: Box::new(push(*left, preds.clone())),
            right: Box::new(push(*right, preds)),
            except,
            all,
        },
        // A condition on PARTITION BY columns keeps or drops whole
        // partitions; any other must see the results of all rows.
        Plan::Window {
            input,
            partition,
            order,
            calls,
        } => {
            let (below, above) = preds.into_iter().partition(|p| {
                let mut only = true;
                p.walk(&mut |e| {
                    if matches!(e, Expr::Column(_)) && !partition.contains(e) {
                        only = false;
                    }
                });
                only && column_span(p).is_some()
            });
            filtered(
                Plan::Window {
                    input: Box::new(push(*input, below)),
                    partition,
                    order,
                    calls,
                },
                above,
            )
        }
        Plan::Sort { input, keys } => Plan::Sort {
            input: Box::new(push(*input, preds)),
            keys,
        },
        Plan::Distinct { input } => filtered(
            Plan::Distinct {
                input: Box::new(push(*input, Vec::new())),
            },
            preds,
        ),
        Plan::Limit {
            input,
            limit,
            offset,
        } => filtered(
            Plan::Limit {
                input: Box::new(push(*input, Vec::new())),
                limit,
                offset,
            },
            preds,
        ),
        Plan::TidScan { input } => Plan::TidScan {
            input: Box::new(push(*input, preds)),
        },
        // Which rows get locked must not depend on an outer query's
        // conditions.
        Plan::LockRows {
            input,
            table,
            indexes,
            filter,
            exprs,
            wait,
        } => filtered(
            Plan::LockRows {
                input: Box::new(push(*input, Vec::new())),
                table,
                indexes,
                filter,
                exprs,
                wait,
            },
            preds,
        ),
        // Each branch of UNION ALL gets the predicates.
        Plan::Append { inputs } => Plan::Append {
            inputs: inputs.into_iter().map(|i| push(i, preds.clone())).collect(),
        },
        // Not into a recursive union: the step reads the rows it produced.
        Plan::RecursiveUnion {
            base,
            step,
            id,
            distinct,
        } => filtered(
            Plan::RecursiveUnion {
                base: Box::new(push(*base, Vec::new())),
                step: Box::new(push(*step, Vec::new())),
                id,
                distinct,
            },
            preds,
        ),
        leaf @ (Plan::Values { .. }
        | Plan::IndexScan { .. }
        | Plan::HashJoin { .. }
        | Plan::WorkTable { .. }) => filtered(leaf, preds),
    }
}

fn boxed(p: Plan, indexes: &mut IndexLookup<'_>) -> Result<Box<Plan>> {
    Ok(Box::new(physical(p, indexes)?))
}

/// Chooses scan and join methods bottom-up.
fn physical(plan: Plan, indexes: &mut IndexLookup<'_>) -> Result<Plan> {
    Ok(match plan {
        Plan::Scan { table, filter } => {
            let mut candidates = match &filter {
                Some(_) => indexes(&table)?,
                None => Vec::new(),
            };
            match filter
                .as_ref()
                .and_then(|f| choose_index(&table, &candidates, f))
            {
                Some((pos, ranges)) => Plan::IndexScan {
                    table,
                    index: Arc::new(candidates.swap_remove(pos)),
                    ranges,
                    filter,
                },
                None => Plan::Scan { table, filter },
            }
        }
        Plan::NestedLoop {
            left,
            right,
            kind,
            on,
        } => {
            let lw = left.width();
            let left = boxed(*left, indexes)?;
            let right = boxed(*right, indexes)?;
            let mut preds = Vec::new();
            if let Some(o) = on {
                conjuncts(o, &mut preds);
            }
            let (mut left_keys, mut right_keys, mut residual) =
                (Vec::new(), Vec::new(), Vec::new());
            for p in preds {
                match equi_key(&p, lw) {
                    Some((l, r)) => {
                        left_keys.push(l);
                        right_keys.push(r);
                    }
                    None => residual.push(p),
                }
            }
            if left_keys.is_empty() {
                Plan::NestedLoop {
                    left,
                    right,
                    kind,
                    on: and_all(residual),
                }
            } else {
                Plan::HashJoin {
                    left,
                    right,
                    kind,
                    left_keys,
                    right_keys,
                    residual: and_all(residual),
                }
            }
        }
        Plan::Filter { input, pred } => Plan::Filter {
            input: boxed(*input, indexes)?,
            pred,
        },
        Plan::Project { input, exprs } => Plan::Project {
            input: boxed(*input, indexes)?,
            exprs,
        },
        Plan::HashJoin {
            left,
            right,
            kind,
            left_keys,
            right_keys,
            residual,
        } => Plan::HashJoin {
            left: boxed(*left, indexes)?,
            right: boxed(*right, indexes)?,
            kind,
            left_keys,
            right_keys,
            residual,
        },
        Plan::Aggregate {
            input,
            group_by,
            aggs,
        } => Plan::Aggregate {
            input: boxed(*input, indexes)?,
            group_by,
            aggs,
        },
        Plan::Sort { input, keys } => Plan::Sort {
            input: boxed(*input, indexes)?,
            keys,
        },
        Plan::Distinct { input } => Plan::Distinct {
            input: boxed(*input, indexes)?,
        },
        Plan::Limit {
            input,
            limit,
            offset,
        } => Plan::Limit {
            input: boxed(*input, indexes)?,
            limit,
            offset,
        },
        Plan::TidScan { input } => Plan::TidScan {
            input: boxed(*input, indexes)?,
        },
        Plan::LockRows {
            input,
            table,
            indexes: keys,
            filter,
            exprs,
            wait,
        } => Plan::LockRows {
            input: boxed(*input, indexes)?,
            table,
            indexes: keys,
            filter,
            exprs,
            wait,
        },
        Plan::Window {
            input,
            partition,
            order,
            calls,
        } => Plan::Window {
            input: boxed(*input, indexes)?,
            partition,
            order,
            calls,
        },
        Plan::Append { inputs } => Plan::Append {
            inputs: inputs
                .into_iter()
                .map(|i| physical(i, indexes))
                .collect::<Result<_>>()?,
        },
        Plan::SetOp {
            left,
            right,
            except,
            all,
        } => Plan::SetOp {
            left: boxed(*left, indexes)?,
            right: boxed(*right, indexes)?,
            except,
            all,
        },
        Plan::RecursiveUnion {
            base,
            step,
            id,
            distinct,
        } => Plan::RecursiveUnion {
            base: boxed(*base, indexes)?,
            step: boxed(*step, indexes)?,
            id,
            distinct,
        },
        leaf @ (Plan::IndexScan { .. } | Plan::Values { .. } | Plan::WorkTable { .. }) => leaf,
    })
}

/// `l = r` with one side over the left input and the other over the right:
/// (left key, right key shifted to the right input's columns).
fn equi_key(p: &Expr, lw: usize) -> Option<(Expr, Expr)> {
    let Expr::Binary {
        op: BinOp::Eq,
        l,
        r,
    } = p
    else {
        return None;
    };
    match (side(l, lw), side(r, lw)) {
        (Side::Left, Side::Right) => Some(((**l).clone(), shift_left(r, lw))),
        (Side::Right, Side::Left) => Some(((**r).clone(), shift_left(l, lw))),
        _ => None,
    }
}

/// A condition `column op constant` or `column IN (constants)` usable as an
/// index bound. The index is chosen with it, and the bounds are set for each
/// run ([`bind_index_bounds`]) if a value is known only then.
struct Cond<'a> {
    col: usize,
    /// The condition is on the column converted to this type: a wider
    /// integer, or a timestamp with or without time zone to the other.
    widened: Option<DataType>,
    /// `Eq` for IN.
    op: BinOp,
    list: bool,
    values: CondValues<'a>,
}

enum CondValues<'a> {
    One(&'a Value),
    /// The values of an IN list that are not NULL (which match nothing).
    Many(Vec<&'a Value>),
    /// Known only when the plan runs: an outer parameter of a correlated
    /// subquery, or a parameter of a prepared statement.
    RunTime,
}

impl Cond<'_> {
    /// Whether an index on the column, of type `ty`, serves the condition.
    fn fits(&self, ty: DataType) -> bool {
        match self.widened {
            None => true,
            Some(DataType::Int8) => matches!(ty, DataType::Int2 | DataType::Int4),
            Some(DataType::Int4) => ty == DataType::Int2,
            // TimeZone is always UTC: the same number and order.
            Some(_) => matches!(ty, DataType::Timestamp | DataType::TimestampTz),
        }
    }

    fn known(&self) -> bool {
        !matches!(self.values, CondValues::RunTime)
    }

    fn single(&self) -> Option<&Value> {
        match self.values {
            CondValues::One(v) => Some(v),
            _ => None,
        }
    }
}

/// Whether `e` is a value known only when the plan runs: an outer
/// parameter, the start of the transaction, or a parameter of a prepared statement (whose plan is kept
/// and reused with other values), or a cast of one.
fn run_time_value(e: &Expr) -> bool {
    match e {
        Expr::OuterParam(_) | Expr::Param(_) | Expr::TxnStart => true,
        Expr::Cast { arg, .. } => {
            matches!(**arg, Expr::OuterParam(_) | Expr::Param(_) | Expr::TxnStart)
        }
        _ => false,
    }
}

/// A column, or an integer column converted to compare it with a value of a
/// wider type (`smallint_col = 5`), or a timestamp converted to compare it
/// with now(). Whether the column has such a type is for the caller to check
/// ([`Cond::fits`]).
fn index_column(e: &Expr) -> Option<(usize, Option<DataType>)> {
    match e {
        Expr::Column(c) => Some((*c, None)),
        Expr::Cast {
            arg,
            to: to @ (DataType::Int4 | DataType::Int8 | DataType::Timestamp | DataType::TimestampTz),
            ..
        } => match **arg {
            Expr::Column(c) => Some((c, Some(*to))),
            _ => None,
        },
        _ => None,
    }
}

/// An index bound as a value of the column's type: `None` if an integer is
/// out of its range.
fn as_column_type(ty: DataType, v: &Value) -> Option<Value> {
    let int = match v {
        Value::Int4(x) => i64::from(*x),
        Value::Int8(x) => *x,
        Value::Timestamp(t) | Value::TimestampTz(t) => {
            return Some(match ty {
                DataType::Timestamp => Value::Timestamp(*t),
                DataType::TimestampTz => Value::TimestampTz(*t),
                _ => v.clone(),
            });
        }
        _ => return Some(v.clone()),
    };
    match ty {
        DataType::Int2 => i16::try_from(int).ok().map(Value::Int2),
        DataType::Int4 => i32::try_from(int).ok().map(Value::Int4),
        _ => Some(v.clone()),
    }
}

fn index_cond(p: &Expr) -> Option<Cond<'_>> {
    if let Expr::InList {
        arg,
        list,
        negated: false,
    } = p
    {
        let (col, widened) = index_column(arg)?;
        let mut known = Vec::with_capacity(list.len());
        let mut run_time = false;
        for e in list {
            match e {
                Expr::Const(v) if v.is_null() => {}
                Expr::Const(v) => known.push(v),
                e if run_time_value(e) => run_time = true,
                _ => return None,
            }
        }
        return Some(Cond {
            col,
            widened,
            op: BinOp::Eq,
            list: true,
            values: if run_time {
                CondValues::RunTime
            } else {
                CondValues::Many(known)
            },
        });
    }
    let Expr::Binary { op, l, r } = p else {
        return None;
    };
    if !matches!(
        op,
        BinOp::Eq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq
    ) {
        return None;
    }
    let ((col, widened), op, value) = match (index_column(l), index_column(r)) {
        (Some(c), None) => (c, *op, r.as_ref()),
        (None, Some(c)) => (c, op.commute(), l.as_ref()),
        _ => return None,
    };
    let values = match value {
        Expr::Const(v) if !v.is_null() => CondValues::One(v),
        e if run_time_value(e) => CondValues::RunTime,
        _ => return None,
    };
    Some(Cond {
        col,
        widened,
        op,
        list: false,
        values,
    })
}

/// Splits an index scan's `filter` into the conjuncts that bound the index
/// keys (as `choose_index` uses them: an equality on each leading column,
/// then ranges on the next) and the rest, for EXPLAIN.
pub fn index_quals(
    table: &RelationInfo,
    index: &IndexInfo,
    filter: &Expr,
) -> (Vec<Expr>, Vec<Expr>) {
    let mut rest = Vec::new();
    conjuncts(filter.clone(), &mut rest);
    let mut used = Vec::new();
    let mut listed = false;
    for &c in &index.columns {
        let col = usize::from(c) - 1;
        let conds: Vec<Option<Cond>> = rest
            .iter()
            .map(|p| index_cond(p).filter(|k| k.fits(table.columns[k.col].ty)))
            .collect();
        let here = |i: &usize| conds[*i].as_ref().is_some_and(|c| c.col == col);
        let list = |i: &usize| conds[*i].as_ref().is_some_and(|c| c.list);
        let (eqs, ranges): (Vec<usize>, Vec<usize>) = (0..rest.len())
            .filter(here)
            .partition(|&i| conds[i].as_ref().is_some_and(|c| c.op == BinOp::Eq));
        let eq = eqs
            .iter()
            .find(|i| !list(i))
            .or_else(|| eqs.first().filter(|_| !listed))
            .copied();
        if let Some(i) = eq {
            listed |= list(&i);
            used.push(rest.remove(i));
            continue;
        }
        let at = used.len();
        for i in ranges.into_iter().rev() {
            used.insert(at, rest.remove(i));
        }
        break;
    }
    (used, rest)
}

/// The smallest key greater than every key starting with `prefix`.
fn successor(prefix: &[u8]) -> Bound<Vec<u8>> {
    let mut k = prefix.to_vec();
    while let Some(last) = k.pop() {
        if last < u8::MAX {
            k.push(last + 1);
            return Bound::Excluded(k);
        }
    }
    Bound::Unbounded
}

fn key_type(t: DataType) -> DataType {
    match t {
        // Same key encoding; avoids the length/typmod check on constants.
        DataType::Varchar(_) => DataType::Text,
        DataType::Char(_) => DataType::Char(None),
        DataType::Numeric(_) => DataType::Numeric(None),
        t => t,
    }
}

fn encode(types: &[DataType], order: &[KeyOrder], values: &[Value]) -> Option<Vec<u8>> {
    let mut k = Vec::new();
    encode_ordered_key(types, order, values, &mut k).ok()?;
    Some(k)
}

/// The position of the chosen index in the candidates, and its key ranges.
type IndexChoice = (usize, Vec<KeyRange>);

/// Picks the index with the most leading columns fixed by equalities
/// (rather one without an IN among them, then one with a range on the next
/// column) and builds its key ranges. An IN gives a range for each of its
/// values; only one is used, so that they do not multiply. A partial index
/// all of whose rows may be wanted serves without a condition on its columns,
/// and is better than another as good: it has fewer entries.
fn choose_index(table: &RelationInfo, indexes: &[IndexInfo], filter: &Expr) -> Option<IndexChoice> {
    let mut preds = Vec::new();
    conjunct_refs(filter, &mut preds);
    let conds: Vec<Cond> = preds
        .iter()
        .filter_map(|p| index_cond(p))
        .filter(|k| k.fits(table.columns[k.col].ty))
        .collect();
    let mut best: Option<((usize, bool, bool, bool), IndexChoice)> = None;
    for (pos, idx) in indexes.iter().enumerate() {
        if !usable(idx, &preds) {
            continue;
        }
        let partial = idx.predicate.is_some();
        let cols: Vec<usize> = idx.columns.iter().map(|&c| usize::from(c) - 1).collect();
        let mut types = Vec::new();
        // The values of the leading columns, one set per range.
        let mut fixed: Vec<Vec<Value>> = vec![Vec::new()];
        let mut listed = false;
        // Whether every bound value is known now.
        let mut known = true;
        for &c in &cols {
            // A known value first: it can bound the scan.
            let Some(eq) = conds
                .iter()
                .filter(|k| k.col == c && k.op == BinOp::Eq && !(k.list && listed))
                .max_by_key(|k| (!k.list, k.known()))
            else {
                break;
            };
            listed |= eq.list;
            types.push(key_type(table.columns[c].ty));
            match &eq.values {
                CondValues::RunTime => known = false,
                values => {
                    let vs = match values {
                        CondValues::Many(vs) => vs.as_slice(),
                        CondValues::One(v) => std::slice::from_ref(v),
                        CondValues::RunTime => &[],
                    };
                    // A value the column's type cannot hold matches no row.
                    fixed = vs
                        .iter()
                        .filter_map(|v| as_column_type(table.columns[c].ty, v))
                        .flat_map(|v| {
                            fixed.iter().map(move |f| {
                                let mut f = f.clone();
                                f.push(v.clone());
                                f
                            })
                        })
                        .collect();
                }
            }
        }
        let eqs = types.len();
        let next: Vec<&Cond> = match cols.get(eqs) {
            Some(&next) => {
                types.push(key_type(table.columns[next].ty));
                conds
                    .iter()
                    .filter(|k| k.col == next && k.op != BinOp::Eq)
                    .collect()
            }
            None => Vec::new(),
        };
        let mut ranged = !next.is_empty();
        // Bounds to set when the subquery runs: a full scan of the index
        // until then (the filter rechecks every row).
        let mut ranges = vec![(Bound::Unbounded, Bound::Unbounded)];
        if known {
            let Some(mut keyed) = fixed
                .into_iter()
                .map(|f| Some((encode(&types[..eqs], &idx.order, &f)?, f)))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            keyed.dedup_by(|a, b| a.0 == b.0);
            ranges.clear();
            for (prefix, values) in keyed {
                let (mut lower, mut upper) = if eqs > 0 {
                    (Bound::Included(prefix.clone()), successor(&prefix))
                } else {
                    (Bound::Unbounded, Bound::Unbounded)
                };
                let mut bounded = false;
                for k in &next {
                    let Some(value) = k.single() else {
                        bounded = true;
                        continue;
                    };
                    let mut v = values.clone();
                    let ty = types[eqs];
                    v.push(as_column_type(ty, value).unwrap_or_else(|| value.clone()));
                    let Some(key) = encode(&types, &idx.order, &v) else {
                        continue;
                    };
                    bounded = true;
                    // Larger values come first in a descending index.
                    let op = match idx.order.get(eqs) {
                        Some(o) if o.desc => k.op.commute(),
                        _ => k.op,
                    };
                    match op {
                        BinOp::Gt => lower = tighter_lower(lower, Bound::Included(after(&key))),
                        BinOp::GtEq => lower = tighter_lower(lower, Bound::Included(key)),
                        BinOp::Lt => upper = tighter_upper(upper, Bound::Excluded(key)),
                        _ => upper = tighter_upper(upper, successor(&key)),
                    }
                }
                ranged &= bounded;
                ranges.push((lower, upper));
            }
        }
        if eqs == 0 && !ranged && !partial {
            continue;
        }
        let score = (eqs, !listed, ranged, partial);
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, (pos, ranges)));
        }
    }
    best.map(|(_, c)| c)
}

/// Sets the key bounds of the index scans in `plan` (not in its
/// subqueries) from their filters: in a correlated subquery's plan, once
/// the outer parameters are replaced by this run's values. A scan whose
/// filter gives no bound (a NULL value) keeps scanning the whole index.
pub fn bind_index_bounds(plan: &mut Plan) {
    if let Plan::IndexScan {
        table,
        index,
        ranges,
        filter: Some(f),
    } = plan
        && let Some((_, r)) = choose_index(table, std::slice::from_ref(index), f)
    {
        *ranges = r;
    }
    for i in plan.inputs_mut() {
        bind_index_bounds(i);
    }
}

/// [`bind_index_bounds`] in `plan` and in the plans of its subqueries
/// (once a prepared statement's parameters are replaced by their values).
pub fn bind_all_index_bounds(plan: &mut Plan) -> Result<()> {
    bind_index_bounds(plan);
    plan.for_each_subplan(&mut |sp| bind_all_index_bounds(&mut sp.plan))
}

/// The smallest key greater than every key starting with `key` (as an
/// inclusive lower bound).
fn after(key: &[u8]) -> Vec<u8> {
    match successor(key) {
        Bound::Excluded(k) => k,
        // All 0xFF: nothing can follow; an impossible-to-reach bound.
        _ => vec![u8::MAX; key.len() + 1],
    }
}

fn tighter_lower(a: Bound<Vec<u8>>, b: Bound<Vec<u8>>) -> Bound<Vec<u8>> {
    match (&a, &b) {
        (Bound::Unbounded, _) => b,
        (_, Bound::Unbounded) => a,
        (Bound::Included(x) | Bound::Excluded(x), Bound::Included(y) | Bound::Excluded(y)) => {
            if y > x { b } else { a }
        }
    }
}

fn tighter_upper(a: Bound<Vec<u8>>, b: Bound<Vec<u8>>) -> Bound<Vec<u8>> {
    match (&a, &b) {
        (Bound::Unbounded, _) => b,
        (_, Bound::Unbounded) => a,
        (Bound::Included(x) | Bound::Excluded(x), Bound::Included(y) | Bound::Excluded(y)) => {
            if y < x { b } else { a }
        }
    }
}
