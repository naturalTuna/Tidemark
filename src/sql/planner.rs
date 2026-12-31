//! Rule-based planner (DESIGN r11): rewrites the binder's logical plan.
//!
//! 1. Push-down: WHERE and ON conjuncts move as close to the scans as is
//!    valid (through inner joins; into the preserved side of an outer join
//!    only from WHERE, into the nullable side only from ON; neither side of
//!    a full join).
//! 2. Scans whose filter has an equality or range condition on the leading
//!    column(s) of an index, or an IN list on one, become index scans (the whole filter is still
//!    rechecked on each row).
//! 3. A sort goes away if an index scan gives its order: the scan chosen for
//!    the condition, or, if there is no condition left to filter by and only
//!    the first rows are wanted (LIMIT), one of an index in that order.
//! 4. min() and max() without GROUP BY read one end of an index, under the
//!    same rule.
//! 5. Joins with an equality between the two sides become hash joins.

use std::borrow::Cow;
use std::ops::Bound;
use std::sync::Arc;

use super::datum::{EPOCH_2000_DAYS, USECS_PER_DAY};
use super::error::Result;
use super::expr::{BinOp, Expr, Func, SubPlan};
use super::plan::{AggCall, AggFunc, JoinKind, KeyRange, Plan, ScanOrder, SortKey};
use crate::access::btree::key::{KeyOrder, encode_ordered_key};
use crate::access::gin::{GinOps, Query};
use crate::catalog::{CatalogError, IndexInfo, RelationInfo, RowTest};
use crate::types::{DataType, Value, zone};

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

/// Whether all rows satisfying the conjuncts `filter` are in the index. An
/// inverted index leaves out rows without keys, which its conditions rule
/// out ([`gin_query`]).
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
pub(super) fn column_span(e: &Expr) -> Option<(usize, usize)> {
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
        // What a call's results do not matter to is known before it.
        Plan::ProjectSet {
            input,
            calls,
            outer,
        } => {
            let width = input.width();
            let (below, above) = preds.into_iter().partition(|p| {
                !p.is_volatile() && column_span(p).is_some_and(|(_, last)| last < width)
            });
            let input = Box::new(push(*input, below));
            let plan = Plan::ProjectSet {
                input,
                calls,
                outer,
            };
            filtered(plan, above)
        }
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
        Plan::Sort { input, keys, top } => Plan::Sort {
            input: Box::new(push(*input, preds)),
            keys,
            top,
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
        | Plan::Function { .. }
        | Plan::IndexScan { .. }
        | Plan::GinScan { .. }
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
            let (chosen, gin) = match &filter {
                Some(f) => (
                    choose_index(&table, &candidates, f, None),
                    choose_gin(&table, &candidates, f),
                ),
                None => (None, None),
            };
            if let (None, Some((pos, query))) = (&chosen, gin) {
                return Ok(Plan::GinScan {
                    table,
                    index: Arc::new(candidates.swap_remove(pos)),
                    query,
                    filter,
                });
            }
            match chosen {
                Some((pos, ranges, _)) => Plan::IndexScan {
                    table,
                    index: Arc::new(candidates.swap_remove(pos)),
                    ranges,
                    order: ScanOrder::Any,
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
        } => {
            if group_by.is_empty()
                && let Some(p) = index_ends(&input, &aggs, indexes)?
            {
                return Ok(p);
            }
            Plan::Aggregate {
                input: boxed(*input, indexes)?,
                group_by,
                aggs,
            }
        }
        Plan::Sort { input, keys, .. } => sorted(*input, keys, None, indexes)?,
        Plan::Distinct { input } => Plan::Distinct {
            input: boxed(*input, indexes)?,
        },
        Plan::Limit {
            input,
            limit,
            offset,
        } => Plan::Limit {
            input: Box::new(match limit {
                Some(n) => first_rows(*input, Some(n.saturating_add(offset)), indexes)?,
                None => physical(*input, indexes)?,
            }),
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
        Plan::ProjectSet {
            input,
            calls,
            outer,
        } => Plan::ProjectSet {
            input: boxed(*input, indexes)?,
            calls,
            outer,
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
        leaf @ (Plan::IndexScan { .. }
        | Plan::GinScan { .. }
        | Plan::Values { .. }
        | Plan::Function { .. }
        | Plan::WorkTable { .. }) => leaf,
    })
}

/// [`physical`] for the input of a LIMIT, which may not be read to its end.
/// `top`: how many of its rows are read at most, if known.
fn first_rows(plan: Plan, top: Option<u64>, indexes: &mut IndexLookup<'_>) -> Result<Plan> {
    Ok(match plan {
        Plan::Project { input, exprs } => Plan::Project {
            input: Box::new(first_rows(*input, top, indexes)?),
            exprs,
        },
        Plan::LockRows {
            input,
            table,
            indexes: keys,
            filter,
            exprs,
            wait,
        } => Plan::LockRows {
            // It may skip rows (SKIP LOCKED, rows changed meanwhile).
            input: Box::new(first_rows(*input, None, indexes)?),
            table,
            indexes: keys,
            filter,
            exprs,
            wait,
        },
        Plan::Sort { input, keys, .. } => sorted(*input, keys, Some(top), indexes)?,
        other => physical(other, indexes)?,
    })
}

/// `input` in the order of `keys`: by an index scan if one gives it, or
/// sorted. `first`: only the first rows may be wanted, and how many at most
/// if that is known.
fn sorted(
    input: Plan,
    keys: Vec<SortKey>,
    first: Option<Option<u64>>,
    indexes: &mut IndexLookup<'_>,
) -> Result<Plan> {
    if let Some(p) = in_index_order(&input, &keys, first.is_some(), indexes)? {
        return Ok(p);
    }
    let input = match input {
        // Columns only: pick them from the rows that are kept, and let the
        // scan below decode the others' sort keys alone.
        Plan::Project { input, exprs }
            if first.flatten().is_some() && exprs.iter().all(|e| matches!(e, Expr::Column(_))) =>
        {
            let keys = keys
                .into_iter()
                .map(|k| SortKey {
                    expr: inline(&k.expr, &exprs),
                    ..k
                })
                .collect();
            return Ok(Plan::Project {
                input: Box::new(sorted(*input, keys, first, indexes)?),
                exprs,
            });
        }
        input => input,
    };
    Ok(Plan::Sort {
        input: boxed(input, indexes)?,
        keys,
        top: first.flatten(),
    })
}

/// The physical plan of `plan` (a scan of one table under projections and
/// filters) if an index scan returns its rows in the order of `keys`.
fn in_index_order(
    plan: &Plan,
    keys: &[SortKey],
    limited: bool,
    indexes: &mut IndexLookup<'_>,
) -> Result<Option<Plan>> {
    Ok(match plan {
        Plan::Project { input, exprs } => {
            let keys: Vec<SortKey> = keys
                .iter()
                .map(|k| SortKey {
                    expr: inline(&k.expr, exprs),
                    ..k.clone()
                })
                .collect();
            in_index_order(input, &keys, limited, indexes)?.map(|p| Plan::Project {
                input: Box::new(p),
                exprs: exprs.clone(),
            })
        }
        Plan::TidScan { input } => in_index_order(input, keys, limited, indexes)?
            .map(|p| Plan::TidScan { input: Box::new(p) }),
        // A condition no index serves: how many rows it drops is unknown.
        Plan::Filter { input, pred } => {
            in_index_order(input, keys, false, indexes)?.map(|p| Plan::Filter {
                input: Box::new(p),
                pred: pred.clone(),
            })
        }
        Plan::Scan { table, filter } => {
            let Some(want) = keys.iter().map(OrderColumn::of).collect::<Option<Vec<_>>>() else {
                return Ok(None);
            };
            let mut candidates = indexes(table)?;
            let choice = match filter {
                Some(f) => choose_index(table, &candidates, f, Some(&want)),
                None => None,
            };
            let choice = match choice {
                Some((pos, ranges, Some(order))) => Some((pos, ranges, order)),
                Some(_) => None,
                None if limited => ordered_index(table, &candidates, filter.as_ref(), &want),
                None => None,
            };
            choice.map(|(pos, ranges, order)| Plan::IndexScan {
                table: table.clone(),
                index: Arc::new(candidates.swap_remove(pos)),
                ranges,
                order,
                filter: filter.clone(),
            })
        }
        _ => None,
    })
}

/// The plan of an aggregation of all rows of `input` into only min() and
/// max(), if an index gives each of them: the first row that is not NULL, in
/// its order. Each is an aggregation of that one row, and a join puts the
/// results side by side (PostgreSQL has a subquery for each).
fn index_ends(
    input: &Plan,
    aggs: &[AggCall],
    indexes: &mut IndexLookup<'_>,
) -> Result<Option<Plan>> {
    let mut all: Option<Plan> = None;
    for a in aggs {
        let (AggFunc::Min | AggFunc::Max, Some(arg), None) = (a.func, &a.arg, &a.filter) else {
            return Ok(None);
        };
        let not_null = Expr::IsNull {
            arg: Box::new(arg.clone()),
            negated: true,
        };
        let input = push(input.clone(), vec![not_null]);
        // A volatile condition stays above the scan, and is for every row.
        let mut above = false;
        input.walk(&mut |p| above |= matches!(p, Plan::Filter { .. }));
        let key = SortKey {
            expr: arg.clone(),
            desc: a.func == AggFunc::Max,
            nulls_first: false,
        };
        if above {
            return Ok(None);
        }
        let Some(rows) = in_index_order(&input, &[key], true, indexes)? else {
            return Ok(None);
        };
        let one = Plan::Aggregate {
            input: Box::new(Plan::Limit {
                input: Box::new(rows),
                limit: Some(1),
                offset: 0,
            }),
            group_by: Vec::new(),
            aggs: vec![a.clone()],
        };
        all = Some(match all {
            None => one,
            Some(left) => Plan::NestedLoop {
                left: Box::new(left),
                right: Box::new(one),
                kind: JoinKind::Inner,
                on: None,
            },
        });
    }
    Ok(all)
}

/// A sort key that is a column of a table.
struct OrderColumn {
    col: usize,
    desc: bool,
    nulls_first: bool,
}

impl OrderColumn {
    fn of(k: &SortKey) -> Option<Self> {
        match k.expr {
            Expr::Column(col) => Some(Self {
                col,
                desc: k.desc,
                nulls_first: k.nulls_first,
            }),
            _ => None,
        }
    }
}

/// The smallest index that gives the order `want` and bounds its keys by
/// every condition in `filter`, for a scan of the first rows.
fn ordered_index(
    table: &RelationInfo,
    indexes: &[IndexInfo],
    filter: Option<&Expr>,
    want: &[OrderColumn],
) -> Option<(usize, Vec<KeyRange>, ScanOrder)> {
    let conds = Conditions::new(table, filter);
    indexes
        .iter()
        .enumerate()
        .filter(|(_, idx)| idx.gin.is_none() && usable(idx, &conds.preds))
        .filter(|(_, idx)| filter.is_none_or(|f| index_quals(table, idx, f).1.is_empty()))
        .filter_map(|(pos, idx)| {
            let order = conds.index_order(idx, want)?;
            Some((pos, conds.bounds(table, idx)?.ranges, order))
        })
        .min_by_key(|(pos, ..)| indexes[*pos].columns.len())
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
    One(Cow<'a, Value>),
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
            Some(_) => matches!(ty, DataType::Timestamp | DataType::TimestampTz),
        }
    }

    fn known(&self) -> bool {
        !matches!(self.values, CondValues::RunTime)
    }

    fn single(&self) -> Option<&Value> {
        match &self.values {
            CondValues::One(v) => Some(v),
            _ => None,
        }
    }

    /// The condition as conditions on the column itself, of type `ty`: none
    /// if an index does not serve it. Only a time compared as one of the
    /// other type, with or without time zone, changes.
    fn on_column(self, ty: DataType) -> Vec<Self> {
        if !self.fits(ty) {
            return Vec::new();
        }
        let to_tz = match self.widened {
            Some(DataType::TimestampTz) if ty == DataType::Timestamp => true,
            Some(DataType::Timestamp) if ty == DataType::TimestampTz => false,
            _ => return vec![self],
        };
        let zone = zone::current();
        let sign = if to_tz { 1 } else { -1 };
        // What the column has where the converted column has `v`.
        let column_value = |v: &Value, days: i64| {
            let (Value::Timestamp(t) | Value::TimestampTz(t)) = v else {
                return v.clone();
            };
            let second = t.div_euclid(1_000_000) + EPOCH_2000_DAYS * 86_400;
            let offset = zone.fixed_offset().unwrap_or_else(|| match to_tz {
                true => zone.at(second).offset,
                false => zone.offset_of_local(second),
            });
            let t = t
                .saturating_add(sign * i64::from(offset) * 1_000_000)
                .saturating_add(days * USECS_PER_DAY);
            match ty {
                DataType::Timestamp => Value::Timestamp(t),
                _ => Value::TimestampTz(t),
            }
        };
        let with = |op: BinOp, days: i64| {
            Some(Cond {
                col: self.col,
                widened: None,
                op,
                list: false,
                values: match &self.values {
                    CondValues::One(v) => CondValues::One(Cow::Owned(column_value(v, days))),
                    CondValues::RunTime => CondValues::RunTime,
                    CondValues::Many(_) => return None,
                },
            })
        };
        if zone.fixed_offset().is_some() {
            return with(self.op, 0).into_iter().collect();
        }
        // Where the clocks change, two values of the column can be the same
        // when converted, or change their order: bounds a day wider (no
        // change is larger) take in every row, and the filter checks them.
        let (lower, upper) = (with(BinOp::GtEq, -1), with(BinOp::LtEq, 1));
        match self.op {
            BinOp::Gt | BinOp::GtEq => lower.into_iter().collect(),
            BinOp::Lt | BinOp::LtEq => upper.into_iter().collect(),
            _ => lower.into_iter().chain(upper).collect(),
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
    // `column = ANY (array)` is such a list.
    if let Expr::Func {
        func: Func::Any(BinOp::Eq),
        args,
    } = p
    {
        let [arg, array] = args.as_slice() else {
            return None;
        };
        let (col, widened) = index_column(arg)?;
        let values = match array {
            Expr::Const(Value::Array(a)) => {
                CondValues::Many(a.items.iter().filter(|v| !v.is_null()).collect())
            }
            Expr::Const(Value::Null) => CondValues::Many(Vec::new()),
            e if run_time_value(e) => CondValues::RunTime,
            _ => return None,
        };
        return Some(Cond {
            col,
            widened,
            op: BinOp::Eq,
            list: true,
            values,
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
        Expr::Const(v) if !v.is_null() => CondValues::One(Cow::Borrowed(v)),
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
            .map(|p| {
                let k = index_cond(p)?;
                let ty = table.columns[k.col].ty;
                k.on_column(ty).into_iter().next()
            })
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
        let mut bounds: Vec<usize> = ranges;
        bounds.extend((0..rest.len()).filter(|&i| not_null_column(&rest[i]) == Some(col)));
        bounds.sort_unstable();
        let at = used.len();
        for i in bounds.into_iter().rev() {
            used.insert(at, rest.remove(i));
        }
        break;
    }
    (used, rest)
}

/// The rows the condition `e` leaves, by the keys that the inverted index
/// `ops` on column `col` of type `ty` has for them. `None`: the index does
/// not serve the condition; `Some(None)`: it does, but the values are known
/// only when the plan runs.
///
/// `e` has to be true of a row for it to be wanted, so a condition that is
/// NULL leaves none. Beyond what PostgreSQL's operator classes serve, `value
/// = ANY (column)` is looked up as well.
fn gin_query(e: &Expr, col: usize, ops: GinOps, ty: DataType) -> Option<Option<Query>> {
    let part = |e: &Expr| gin_query(e, col, ops, ty);
    let (func, args) = match e {
        Expr::And(l, r) => {
            return match (part(l), part(r)) {
                (Some(a), Some(b)) => Some(a.zip(b).and_then(|(a, b)| Query::and(vec![a, b]))),
                (a, b) => a.or(b),
            };
        }
        Expr::Or(l, r) => {
            let (a, b) = (part(l)?, part(r)?);
            return Some(a.zip(b).map(|(a, b)| Query::Any(vec![a, b])));
        }
        Expr::Func { func, args } => (func, args),
        _ => return None,
    };
    let [a, b] = args.as_slice() else {
        return None;
    };
    // The keys of text and varchar elements are the same.
    let string = |t: DataType| match t {
        DataType::Array(e) => matches!(e.ty(), DataType::Text | DataType::Varchar(_)),
        _ => false,
    };
    let column = |e: &Expr| match e {
        Expr::Column(c) => *c == col,
        Expr::Cast { arg, to, .. } => {
            matches!(**arg, Expr::Column(c) if c == col) && string(ty) && string(*to)
        }
        _ => false,
    };
    let json = ops != GinOps::Array;
    let value = match func {
        Func::JsonContains if json && column(a) => b,
        Func::JsonExists | Func::JsonExistsAny | Func::JsonExistsAll
            if ops == GinOps::Jsonb && column(a) =>
        {
            b
        }
        Func::ArrayContains if !json && column(a) => b,
        Func::ArrayOverlap if !json && column(a) => b,
        Func::ArrayOverlap | Func::Any(BinOp::Eq) if !json && column(b) => a,
        _ => return None,
    };
    let value = match value {
        Expr::Const(v) => v,
        e if run_time_value(e) => return Some(None),
        _ => return None,
    };
    if value.is_null() {
        return Some(Some(Query::NOTHING));
    }
    let names = || match value {
        Value::Array(a) => (a.items.iter())
            .filter_map(|v| match v {
                Value::Text(s) => ops.has_name(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let query = match func {
        Func::JsonContains | Func::ArrayContains => ops.contains(ty, value).ok()?,
        Func::ArrayOverlap => ops.overlaps(ty, value).ok()?,
        Func::Any(_) => ops.has_element(ty, value).ok()?,
        Func::JsonExistsAny => Some(Query::Any(names())),
        Func::JsonExistsAll => Query::and(names()),
        _ => match value {
            Value::Text(s) => ops.has_name(s),
            _ => None,
        },
    };
    // Without keys to look for, the index is of no use.
    query.map(Some)
}

/// What the inverted index `index` can look for of the conjuncts of
/// `filter` (see [`gin_query`]), and which of them that is.
fn gin_search(
    table: &RelationInfo,
    index: &IndexInfo,
    filter: &Expr,
) -> Option<(Option<Query>, Vec<bool>)> {
    let (Some(ops), &[c]) = (index.gin, index.columns.as_slice()) else {
        return None;
    };
    let col = usize::from(c).checked_sub(1)?;
    let ty = table.columns.get(col)?.ty;
    let mut preds = Vec::new();
    conjunct_refs(filter, &mut preds);
    let found: Vec<Option<Option<Query>>> =
        (preds.iter().map(|p| gin_query(p, col, ops, ty))).collect();
    let served: Vec<bool> = found.iter().map(Option::is_some).collect();
    if !served.contains(&true) {
        return None;
    }
    let parts: Option<Vec<Query>> = found.into_iter().flatten().collect();
    Some((parts.and_then(Query::and), served))
}

/// Picks the inverted index that serves the most conjuncts (then a partial
/// one, then one whose keys tell more), and what to look for in it.
fn choose_gin(
    table: &RelationInfo,
    indexes: &[IndexInfo],
    filter: &Expr,
) -> Option<(usize, Option<Query>)> {
    if indexes.iter().all(|i| i.gin.is_none()) {
        return None;
    }
    let mut preds = Vec::new();
    conjunct_refs(filter, &mut preds);
    (indexes.iter().enumerate())
        .filter(|(_, i)| usable(i, &preds))
        .filter_map(|(pos, i)| {
            let (query, served) = gin_search(table, i, filter)?;
            let served = served.iter().filter(|s| **s).count();
            let paths = i.gin == Some(GinOps::JsonbPath);
            Some(((served, i.predicate.is_some(), paths), pos, query))
        })
        .max_by_key(|(score, pos, _)| (*score, std::cmp::Reverse(*pos)))
        .map(|(_, pos, query)| (pos, query))
}

/// [`index_quals`] for an inverted index.
pub fn gin_quals(table: &RelationInfo, index: &IndexInfo, filter: &Expr) -> (Vec<Expr>, Vec<Expr>) {
    let mut preds = Vec::new();
    conjuncts(filter.clone(), &mut preds);
    let served = gin_search(table, index, filter).map_or_else(Vec::new, |(_, s)| s);
    let mut served = served.into_iter();
    preds
        .into_iter()
        .partition(|_| served.next().unwrap_or(false))
}

/// The column of `column IS NOT NULL`.
fn not_null_column(e: &Expr) -> Option<usize> {
    match e {
        Expr::IsNull { arg, negated: true } => match **arg {
            Expr::Column(c) => Some(c),
            _ => None,
        },
        _ => None,
    }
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

/// The position of the chosen index in the candidates, its key ranges, and
/// how to scan it for the order asked for (`None` if it does not give it).
type IndexChoice = (usize, Vec<KeyRange>, Option<ScanOrder>);

/// The conjuncts of a scan's filter.
struct Conditions<'a> {
    preds: Vec<&'a Expr>,
    /// Those an index on their column can serve.
    conds: Vec<Cond<'a>>,
}

/// The part of an index that conditions leave to scan.
struct IndexBounds {
    /// How many leading columns are fixed by equalities.
    eqs: usize,
    /// Whether one of them is by an IN.
    listed: bool,
    /// Whether the next column has a range.
    ranged: bool,
    ranges: Vec<KeyRange>,
}

impl<'a> Conditions<'a> {
    fn new(table: &RelationInfo, filter: Option<&'a Expr>) -> Self {
        let mut preds = Vec::new();
        if let Some(f) = filter {
            conjunct_refs(f, &mut preds);
        }
        let conds = preds
            .iter()
            .filter_map(|p| index_cond(p))
            .flat_map(|k| {
                let ty = table.columns[k.col].ty;
                k.on_column(ty)
            })
            .collect();
        Self { preds, conds }
    }

    /// Whether the rows that pass have one value in the column.
    fn constant(&self, col: usize) -> bool {
        let fixes = |k: &Cond<'_>| k.col == col && k.op == BinOp::Eq && !k.list;
        self.conds.iter().any(fixes)
    }

    /// Whether the rows that pass have no NULL in the column. (That it is
    /// declared NOT NULL says nothing about the rows an older snapshot
    /// sees.)
    fn not_null(&self, col: usize) -> bool {
        self.conds.iter().any(|k| k.col == col)
            || self.preds.iter().any(|p| not_null_column(p) == Some(col))
    }

    /// The direction in which a scan of `idx` returns the rows that pass in
    /// the order `want`, if one does. A column with only one value does not
    /// matter to the order, on either side.
    fn index_order(&self, idx: &IndexInfo, want: &[OrderColumn]) -> Option<ScanOrder> {
        let mut direction = None;
        let mut seen: Vec<usize> = Vec::new();
        let mut columns = idx.columns.iter().enumerate();
        for w in want {
            if self.constant(w.col) || seen.contains(&w.col) {
                continue;
            }
            let at = loop {
                let (i, &c) = columns.next()?;
                let c = usize::from(c) - 1;
                if c == w.col {
                    break i;
                }
                if !self.constant(c) && !seen.contains(&c) {
                    return None;
                }
            };
            seen.push(w.col);
            let o = idx.order.get(at).copied().unwrap_or_default();
            let no_nulls = self.not_null(w.col);
            let this = if o.desc == w.desc && (no_nulls || o.nulls_first == w.nulls_first) {
                ScanOrder::Forward
            } else if o.desc != w.desc && (no_nulls || o.nulls_first != w.nulls_first) {
                ScanOrder::Backward
            } else {
                return None;
            };
            if *direction.get_or_insert(this) != this {
                return None;
            }
        }
        Some(direction.unwrap_or(ScanOrder::Forward))
    }

    /// The key ranges of `idx` that hold the rows that pass. An IN gives a
    /// range for each of its values; only one is used, so that they do not
    /// multiply.
    fn bounds(&self, table: &RelationInfo, idx: &IndexInfo) -> Option<IndexBounds> {
        let cols: Vec<usize> = idx.columns.iter().map(|&c| usize::from(c) - 1).collect();
        let mut types = Vec::new();
        // The values of the leading columns, one set per range.
        let mut fixed: Vec<Vec<Value>> = vec![Vec::new()];
        let mut listed = false;
        // Whether every bound value is known now.
        let mut known = true;
        for &c in &cols {
            // A known value first: it can bound the scan.
            let Some(eq) = self
                .conds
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
                        CondValues::One(v) => &[&**v],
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
                self.conds
                    .iter()
                    .filter(|k| k.col == next && k.op != BinOp::Eq)
                    .collect()
            }
            None => Vec::new(),
        };
        let mut ranged = !next.is_empty();
        // Every condition on the column is false or NULL for a NULL.
        let not_null = cols
            .get(eqs)
            .filter(|&&c| self.not_null(c))
            .map(|_| idx.order.get(eqs).copied().unwrap_or_default());
        // Bounds to set when the subquery runs: a full scan of the index
        // until then (the filter rechecks every row).
        let mut ranges = vec![(Bound::Unbounded, Bound::Unbounded)];
        if known {
            let mut keyed = fixed
                .into_iter()
                .map(|f| Some((encode(&types[..eqs], &idx.order, &f)?, f)))
                .collect::<Option<Vec<_>>>()?;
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
                if let Some(order) = not_null {
                    let mut fence = prefix.clone();
                    fence.push(order.null_fence());
                    if order.nulls_first {
                        lower = tighter_lower(lower, Bound::Included(fence));
                    } else {
                        upper = tighter_upper(upper, Bound::Excluded(fence));
                    }
                }
                ranges.push((lower, upper));
            }
        }
        Some(IndexBounds {
            eqs,
            listed,
            ranged,
            ranges,
        })
    }
}

/// Picks the index with the most leading columns fixed by equalities
/// (rather one without an IN among them, then one with a range on the next
/// column, then one that gives the order `want`). A partial index all of
/// whose rows may be wanted serves without a condition on its columns, and is
/// better than another as good: it has fewer entries.
fn choose_index(
    table: &RelationInfo,
    indexes: &[IndexInfo],
    filter: &Expr,
    want: Option<&[OrderColumn]>,
) -> Option<IndexChoice> {
    let conds = Conditions::new(table, Some(filter));
    // The conditions an inverted index serves are taken to leave fewer rows
    // than a range, but more than an equality.
    let gin = choose_gin(table, indexes, filter).is_some();
    let mut best = None;
    let mut best_score = None;
    for (pos, idx) in indexes.iter().enumerate() {
        if idx.gin.is_some() || !usable(idx, &conds.preds) {
            continue;
        }
        let partial = idx.predicate.is_some();
        let Some(b) = conds.bounds(table, idx) else {
            continue;
        };
        if b.eqs == 0 && (gin || !b.ranged && !partial) {
            continue;
        }
        let order = want.and_then(|w| conds.index_order(idx, w));
        let score = (b.eqs, !b.listed, b.ranged, order.is_some(), partial);
        if best_score.is_none_or(|s| score > s) {
            best_score = Some(score);
            best = Some((pos, b.ranges, order));
        }
    }
    best
}

/// Sets the key bounds of the index scans in `plan` (not in its
/// subqueries) from their filters: in a correlated subquery's plan, once
/// the outer parameters are replaced by this run's values. A scan whose
/// filter gives no bound (a NULL value) keeps scanning the whole index.
///
/// A condition on an inverted index may turn out to say nothing
/// (`@> '{}'`): then the table is scanned instead.
pub fn bind_index_bounds(plan: &mut Plan) {
    if let Plan::GinScan {
        table,
        index,
        query,
        filter,
    } = plan
    {
        let found = filter.as_ref().and_then(|f| gin_search(table, index, f));
        match found {
            Some((q, _)) => *query = q,
            None => {
                *plan = Plan::Scan {
                    table: table.clone(),
                    filter: filter.take(),
                };
            }
        }
    }
    if let Plan::IndexScan {
        table,
        index,
        ranges,
        filter: Some(f),
        ..
    } = plan
        && let Some(b) = Conditions::new(table, Some(f)).bounds(table, index)
    {
        *ranges = b.ranges;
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
