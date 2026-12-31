//! EXPLAIN: the optimized plan of a query or DML statement as indented
//! text, one line per row of a single `QUERY PLAN` column.
//!
//! The layout follows PostgreSQL's text format (node name, its details
//! indented under it, inputs prefixed with `->`), without costs or row
//! estimates: the planner is rule-based and keeps no statistics (DESIGN
//! r11). Projections are not shown as nodes, as in PostgreSQL.
//!
//! EXPLAIN ANALYZE runs the statement and adds to each node its actual
//! time to the first row and in all (milliseconds, including its inputs)
//! and its row count, the memory it held and what it wrote to disk if that
//! is more than a little, then the whole statement's execution time.
//!
//! Subqueries in expressions are shown as `InitPlan n`, listed under the
//! node whose expressions use them, numbered in the order they are printed.

use std::cell::RefCell;
use std::time::Duration;

use super::binder::Bound;
use super::datum::format_value;
use super::exec::{Instrument, NodeStats};
use super::expr::{Expr, Func, SubKind, SubPlan, SubResult};
use super::plan::{
    AggCall, AggFunc, Frame, FrameBound, JoinKind, Plan, ScanOrder, SortKey, WindowCall, WindowFunc,
};
use super::planner;
use crate::types::{DataType, Value};

/// What running the statement measured (EXPLAIN ANALYZE).
pub struct Analysis {
    pub nodes: Instrument,
    /// Rows the statement returned or changed.
    pub rows: u64,
    pub total: Duration,
}

/// The lines of the plan of `bound` (already optimized; with `analysis`,
/// the plan it was run with).
pub fn lines(bound: &Bound, analysis: Option<&Analysis>) -> Vec<String> {
    INIT_PLANS.with(|r| r.borrow_mut().clear());
    let mut out = Vec::new();
    let ctx = Ctx {
        nodes: analysis.map(|a| &a.nodes),
        q: false,
    };
    let (head, plan) = match bound {
        Bound::Query { plan, .. } => {
            node(plan, &ctx.with(plan), 0, false, &mut out);
            (None, None)
        }
        Bound::Insert { table, source, .. } => {
            (Some(format!("Insert on {}", table.name)), Some(source))
        }
        Bound::Update { table, scan, .. } => {
            (Some(format!("Update on {}", table.name)), Some(scan))
        }
        Bound::Delete { table, scan, .. } => {
            (Some(format!("Delete on {}", table.name)), Some(scan))
        }
        Bound::Explain { inner, .. } => return lines(inner, analysis),
    };
    if let (Some(head), Some(plan)) = (head, plan) {
        // The statement node: its time is the whole run, its rows the
        // rows changed (PostgreSQL shows 0 rows without RETURNING).
        let actual = analysis.map(|a| {
            actual(&NodeStats {
                calls: 1,
                rows: a.rows,
                first: Some(a.total),
                total: a.total,
                ..NodeStats::default()
            })
        });
        out.push(format!("{head}{}", actual.unwrap_or_default()));
        if let Bound::Insert {
            conflict: Some(c), ..
        } = bound
        {
            let what = if c.update.is_some() {
                "UPDATE"
            } else {
                "NOTHING"
            };
            out.push(format!("  Conflict Resolution: {what}"));
            if !c.arbiters.is_empty() {
                let names: Vec<&str> = c.arbiters.iter().map(|a| a.1.as_str()).collect();
                out.push(format!("  Conflict Arbiter Indexes: {}", names.join(", ")));
            }
        }
        let subs: Vec<&SubPlan> = bound.own_exprs().into_iter().flat_map(subplans).collect();
        init_plans(&subs, &ctx, 2, &mut out);
        node(plan, &ctx.with(plan), 2, true, &mut out);
    }
    if let Some(a) = analysis {
        out.push(format!("Execution Time: {} ms", ms(a.total)));
    }
    out
}

struct Ctx<'a> {
    nodes: Option<&'a Instrument>,
    /// Qualify column names with their table's name.
    q: bool,
}

impl<'a> Ctx<'a> {
    fn with(&self, plan: &Plan) -> Ctx<'a> {
        Ctx {
            nodes: self.nodes,
            q: qualify(plan),
        }
    }
}

fn ms(d: Duration) -> String {
    format!("{:.3}", d.as_secs_f64() * 1000.0)
}

/// ` (actual time=first..total rows=n)`, or ` (never executed)`.
fn actual(s: &NodeStats) -> String {
    if s.calls == 0 {
        return " (never executed)".to_owned();
    }
    let first = s.first.unwrap_or(s.total);
    // Summed over the runs (PostgreSQL shows per-run averages).
    let loops = if s.loops > 0 {
        format!(" loops={}", s.loops)
    } else {
        String::new()
    };
    format!(
        " (actual time={}..{} rows={}{loops})",
        ms(first),
        ms(s.total),
        s.rows
    )
}

/// What a node used of the statement's memory and wrote to disk, if that is
/// worth a line.
fn space(s: &NodeStats) -> Option<String> {
    const LITTLE: u64 = 16 << 10;
    let kb = |bytes: u64| bytes.div_ceil(1 << 10);
    if s.large_values > 0 {
        // Only scans read them, and they keep no rows.
        return Some(format!("Large values: {}", s.large_values));
    }
    match (s.memory, s.disk) {
        (m, 0) if m < LITTLE => None,
        (m, 0) => Some(format!("Memory: {}kB", kb(m))),
        (m, d) => Some(format!("Memory: {}kB  Disk: {}kB", kb(m), kb(d))),
    }
}

/// Whether column names need their table's name: more than one table.
fn qualify(plan: &Plan) -> bool {
    fn scans(p: &Plan) -> usize {
        match p {
            Plan::Scan { .. } | Plan::IndexScan { .. } | Plan::GinScan { .. } => 1,
            Plan::Values { .. } | Plan::Function { .. } => 0,
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::Aggregate { input, .. }
            | Plan::Window { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Distinct { input }
            | Plan::TidScan { input }
            | Plan::LockRows { input, .. }
            | Plan::Limit { input, .. } => scans(input),
            Plan::NestedLoop { left, right, .. }
            | Plan::HashJoin { left, right, .. }
            | Plan::SetOp { left, right, .. } => scans(left) + scans(right),
            Plan::Append { inputs } => inputs.iter().map(scans).sum(),
            Plan::RecursiveUnion { base, step, .. } => scans(base) + scans(step),
            Plan::WorkTable { .. } => 1,
        }
    }
    scans(plan) > 1
}

thread_local! {
    /// The subqueries numbered so far by the EXPLAIN being printed (by
    /// address; `InitPlan n` is entry n - 1).
    static INIT_PLANS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The number shown for subquery `sp`, assigned when first printed.
fn init_plan_number(sp: &SubPlan) -> usize {
    let addr = sp as *const SubPlan as usize;
    INIT_PLANS.with(|r| {
        let mut r = r.borrow_mut();
        match r.iter().position(|&a| a == addr) {
            Some(i) => i + 1,
            None => {
                r.push(addr);
                r.len()
            }
        }
    })
}

/// The subqueries in `e` (not those inside their plans).
fn subplans(e: &Expr) -> Vec<&SubPlan> {
    fn go<'a>(e: &'a Expr, out: &mut Vec<&'a SubPlan>) {
        match e {
            Expr::SubPlan(sp) => {
                out.push(sp);
                if let SubKind::In(arg) = &sp.kind {
                    go(arg, out);
                }
                sp.params.iter().for_each(|p| go(p, out));
            }
            Expr::Const(_)
            | Expr::Column(_)
            | Expr::Param(_)
            | Expr::TxnStart
            | Expr::OuterParam(_) => {}
            Expr::Sequence(c) => c.args.iter().for_each(|a| go(a, out)),
            Expr::Session(c) => c.args.iter().for_each(|a| go(a, out)),
            Expr::Neg(a) | Expr::Not(a) => go(a, out),
            Expr::IsNull { arg, .. } | Expr::Cast { arg, .. } | Expr::Lookup { arg, .. } => {
                go(arg, out)
            }
            Expr::Binary { l, r, .. } | Expr::And(l, r) | Expr::Or(l, r) => {
                go(l, out);
                go(r, out);
            }
            Expr::Case { whens, otherwise } => {
                for (c, t) in whens {
                    go(c, out);
                    go(t, out);
                }
                if let Some(o) = otherwise {
                    go(o, out);
                }
            }
            Expr::Like { arg, pattern, .. } | Expr::Regex { arg, pattern, .. } => {
                go(arg, out);
                go(pattern, out);
            }
            Expr::InList { arg, list, .. } => {
                go(arg, out);
                list.iter().for_each(|x| go(x, out));
            }
            Expr::Coalesce(args) | Expr::Func { args, .. } => args.iter().for_each(|x| go(x, out)),
        }
    }
    let mut out = Vec::new();
    go(e, &mut out);
    out
}

/// The expressions of `plan` itself (not of its inputs).
fn own_exprs(plan: &Plan) -> Vec<&Expr> {
    match plan {
        Plan::Scan { filter, .. }
        | Plan::IndexScan { filter, .. }
        | Plan::GinScan { filter, .. } => filter.iter().collect(),
        Plan::Values { rows, .. } => rows.iter().flatten().collect(),
        Plan::Function { args, .. } => args.iter().collect(),
        Plan::ProjectSet { calls, .. } => calls.iter().flat_map(|c| &c.args).collect(),
        Plan::Filter { pred, .. } => vec![pred],
        Plan::Project { exprs, .. } => exprs.iter().collect(),
        Plan::NestedLoop { on, .. } => on.iter().collect(),
        Plan::HashJoin {
            left_keys,
            right_keys,
            residual,
            ..
        } => left_keys
            .iter()
            .chain(right_keys)
            .chain(residual.iter())
            .collect(),
        Plan::Aggregate { group_by, aggs, .. } => group_by
            .iter()
            .chain(aggs.iter().flat_map(AggCall::exprs))
            .collect(),
        Plan::Window {
            partition,
            order,
            calls,
            ..
        } => partition
            .iter()
            .chain(order.iter().map(|k| &k.expr))
            .chain(calls.iter().flat_map(WindowCall::exprs))
            .collect(),
        Plan::Sort { keys, .. } => keys.iter().map(|k| &k.expr).collect(),
        Plan::Distinct { .. }
        | Plan::Limit { .. }
        | Plan::TidScan { .. }
        | Plan::LockRows { .. }
        | Plan::Append { .. }
        | Plan::SetOp { .. }
        | Plan::RecursiveUnion { .. }
        | Plan::WorkTable { .. } => Vec::new(),
    }
}

/// `InitPlan` for a subquery run once, `SubPlan` for a correlated one
/// (run for each outer row), as in PostgreSQL.
fn sub_label(sp: &SubPlan) -> &'static str {
    if sp.correlated() {
        "SubPlan"
    } else {
        "InitPlan"
    }
}

/// Appends `InitPlan n` (or `SubPlan n`) and the plan of each subquery, at
/// `indent`. The parameters of a correlated one are listed with it:
/// `$outer1` and so on in its plan.
fn init_plans(subs: &[&SubPlan], ctx: &Ctx<'_>, indent: usize, out: &mut Vec<String>) {
    let pad = " ".repeat(indent);
    for sp in subs {
        out.push(format!("{pad}{} {}", sub_label(sp), init_plan_number(sp)));
        if !sp.correlated() {
            node(&sp.plan, &ctx.with(&sp.plan), indent + 2, true, out);
            continue;
        }
        // The nodes of a correlated subquery sum its runs; a subquery that
        // never ran (or the statement was not analyzed) shows none.
        let summed = match (ctx.nodes, &sp.result) {
            (Some(_), Some(SubResult::PerRow(c))) => {
                Some(c.instrument(&sp.plan).unwrap_or_default())
            }
            (Some(_), _) => Some(Instrument::default()),
            (None, _) => None,
        };
        let sub = Ctx {
            nodes: summed.as_ref(),
            q: qualify(&sp.plan),
        };
        node(&sp.plan, &sub, indent + 2, true, out);
    }
}

/// Appends the lines of `plan` at `indent`; `child` adds the `->` arrow.
fn node(plan: &Plan, ctx: &Ctx<'_>, indent: usize, child: bool, out: &mut Vec<String>) {
    node_with(plan, ctx, indent, child, Vec::new(), out)
}

/// [`node`], also listing `above`: the subqueries of projections folded
/// into this node.
fn node_with<'p>(
    plan: &'p Plan,
    ctx: &Ctx<'_>,
    indent: usize,
    child: bool,
    mut above: Vec<&'p SubPlan>,
    out: &mut Vec<String>,
) {
    if let Plan::TidScan { input } = plan {
        return node_with(input, ctx, indent, child, above, out);
    }
    let q = ctx.q;
    let pad = " ".repeat(indent);
    let arrow = if child { "->  " } else { "" };
    let detail = " ".repeat(indent + if child { 6 } else { 2 });
    let mut details: Vec<String> = Vec::new();
    let mut inputs: Vec<&Plan> = Vec::new();
    let name = match plan {
        Plan::Scan { table, filter } => {
            if let Some(f) = filter {
                details.push(format!("Filter: {}", expr(f, &labels(plan, q))));
            }
            format!("Seq Scan on {}", table.name)
        }
        Plan::IndexScan {
            table,
            index,
            order,
            filter,
            ..
        } => {
            let l = labels(plan, q);
            if let Some(f) = filter {
                let (cond, rest) = planner::index_quals(table, index, f);
                if !cond.is_empty() {
                    details.push(format!("Index Cond: {}", conj(&cond, &l)));
                }
                if !rest.is_empty() {
                    details.push(format!("Filter: {}", conj(&rest, &l)));
                }
            }
            let back = match order {
                ScanOrder::Backward => " Backward",
                ScanOrder::Any | ScanOrder::Forward => "",
            };
            format!("Index Scan{back} using {} on {}", index.name, table.name)
        }
        Plan::GinScan {
            table,
            index,
            filter,
            ..
        } => {
            let l = labels(plan, q);
            if let Some(f) = filter {
                let (cond, rest) = planner::gin_quals(table, index, f);
                details.push(format!("Index Cond: {}", conj(&cond, &l)));
                if !rest.is_empty() {
                    details.push(format!("Filter: {}", conj(&rest, &l)));
                }
            }
            format!("Index Scan using {} on {}", index.name, table.name)
        }
        Plan::Values { rows, width } => {
            if rows.len() == 1 && *width == 0 {
                "Result".to_owned()
            } else {
                details.push(format!("Rows: {}", rows.len()));
                "Values Scan".to_owned()
            }
        }
        Plan::Function { func, .. } => format!("Function Scan on {}", func.name()),
        Plan::Filter { input, pred } => {
            details.push(format!("Filter: {}", expr(pred, &labels(input, q))));
            inputs.push(input);
            "Filter".to_owned()
        }
        // Projections are folded into their input.
        Plan::Project { input, exprs } => {
            above.extend(exprs.iter().flat_map(subplans));
            return node_with(input, ctx, indent, child, above, out);
        }
        Plan::NestedLoop {
            left,
            right,
            kind,
            on,
        } => {
            if let Some(on) = on {
                details.push(format!("Join Filter: {}", expr(on, &labels(plan, q))));
            }
            inputs.extend([left.as_ref(), right.as_ref()]);
            match kind {
                JoinKind::Inner => "Nested Loop",
                JoinKind::Left => "Nested Loop Left Join",
                JoinKind::Right => "Nested Loop Right Join",
                JoinKind::Full => "Nested Loop Full Join",
            }
            .to_owned()
        }
        Plan::HashJoin {
            left,
            right,
            kind,
            left_keys,
            right_keys,
            residual,
        } => {
            let (ll, rl) = (labels(left, q), labels(right, q));
            let keys: Vec<String> = left_keys
                .iter()
                .zip(right_keys)
                .map(|(l, r)| format!("({} = {})", expr(l, &ll), expr(r, &rl)))
                .collect();
            details.push(format!("Hash Cond: {}", and_list(keys)));
            if let Some(r) = residual {
                details.push(format!("Join Filter: {}", expr(r, &labels(plan, q))));
            }
            inputs.extend([left.as_ref(), right.as_ref()]);
            match kind {
                JoinKind::Inner => "Hash Join",
                JoinKind::Left => "Hash Left Join",
                JoinKind::Right => "Hash Right Join",
                JoinKind::Full => "Hash Full Join",
            }
            .to_owned()
        }
        Plan::Aggregate {
            input, group_by, ..
        } => {
            inputs.push(input);
            if group_by.is_empty() {
                "Aggregate".to_owned()
            } else {
                let l = labels(input, q);
                let keys: Vec<String> = group_by.iter().map(|g| expr(g, &l)).collect();
                details.push(format!("Group Key: {}", keys.join(", ")));
                "HashAggregate".to_owned()
            }
        }
        Plan::Window {
            input,
            partition,
            order,
            ..
        } => {
            let l = labels(input, q);
            details.push(format!("Window: {}", window(partition, order, &l)));
            inputs.push(input);
            "WindowAgg".to_owned()
        }
        Plan::ProjectSet { input, .. } => {
            inputs.push(input);
            "ProjectSet".to_owned()
        }
        Plan::Sort { input, keys, top } => {
            let l = labels(input, q);
            let keys: Vec<String> = keys.iter().map(|k| sort_key(k, &l)).collect();
            details.push(format!("Sort Key: {}", keys.join(", ")));
            if let Some(n) = top {
                details.push(format!("Top-N: {n}"));
            }
            inputs.push(input);
            "Sort".to_owned()
        }
        Plan::Distinct { input } => {
            inputs.push(input);
            "Distinct".to_owned()
        }
        Plan::Limit {
            input,
            limit,
            offset,
        } => {
            match limit {
                Some(n) => details.push(format!("Count: {n}")),
                None => details.push("Count: ALL".to_owned()),
            }
            if *offset > 0 {
                details.push(format!("Offset: {offset}"));
            }
            inputs.push(input);
            "Limit".to_owned()
        }
        Plan::TidScan { .. } => String::new(), // shown as its input
        Plan::LockRows { input, .. } => {
            inputs.push(input);
            "LockRows".to_owned()
        }
        Plan::Append { inputs: i } => {
            inputs.extend(i.iter());
            "Append".to_owned()
        }
        Plan::SetOp {
            left,
            right,
            except,
            all,
        } => {
            inputs.extend([left.as_ref(), right.as_ref()]);
            let op = if *except { "Except" } else { "Intersect" };
            format!("HashSetOp {op}{}", if *all { " All" } else { "" })
        }
        Plan::RecursiveUnion { base, step, .. } => {
            inputs.push(base);
            inputs.push(step);
            "Recursive Union".to_owned()
        }
        Plan::WorkTable { name, .. } => format!("WorkTable Scan on {name}"),
    };
    let stats = ctx.nodes.map(|n| n.get(plan).unwrap_or_default());
    let shown = stats.as_ref().map(actual).unwrap_or_default();
    out.push(format!("{pad}{arrow}{name}{shown}"));
    details.extend(stats.as_ref().and_then(space));
    for d in details {
        out.push(format!("{detail}{d}"));
    }
    let next = indent + if child { 6 } else { 2 };
    let mut subs: Vec<&SubPlan> = own_exprs(plan).into_iter().flat_map(subplans).collect();
    subs.extend(above);
    init_plans(&subs, ctx, next, out);
    for i in inputs {
        node(i, ctx, next, true, out);
    }
}

/// Names for the output columns of `plan`.
fn labels(plan: &Plan, q: bool) -> Vec<String> {
    match plan {
        Plan::Scan { table, .. } | Plan::IndexScan { table, .. } | Plan::GinScan { table, .. } => {
            table
                .columns
                .iter()
                .map(|c| {
                    if q {
                        format!("{}.{}", table.name, c.name)
                    } else {
                        c.name.clone()
                    }
                })
                .collect()
        }
        Plan::Values { width, .. } => (1..=*width).map(|i| format!("column{i}")).collect(),
        Plan::Function { func, .. } => match func.width() {
            2 => vec!["key".to_owned(), "value".to_owned()],
            _ => vec![func.name().to_owned()],
        },
        Plan::Filter { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Distinct { input }
        | Plan::TidScan { input }
        | Plan::LockRows { input, .. }
        | Plan::Limit { input, .. } => labels(input, q),
        Plan::ProjectSet { input, calls, .. } => {
            let mut l = labels(input, q);
            let calls: Vec<String> = calls
                .iter()
                .flat_map(|c| {
                    let args: Vec<String> = c.args.iter().map(|a| expr(a, &l)).collect();
                    let call = format!("{}({})", c.func.name(), args.join(", "));
                    match c.func.width() {
                        2 => vec![format!("({call}).key"), format!("({call}).value")],
                        _ => vec![call],
                    }
                })
                .collect();
            l.extend(calls);
            l
        }
        Plan::Append { inputs } => inputs.first().map_or_else(Vec::new, |i| labels(i, q)),
        Plan::SetOp { left, .. } => labels(left, q),
        Plan::RecursiveUnion { base, .. } => labels(base, q),
        Plan::WorkTable { name, columns, .. } => columns
            .iter()
            .map(|c| if q { format!("{name}.{c}") } else { c.clone() })
            .collect(),
        Plan::Project { input, exprs } => {
            let l = labels(input, q);
            exprs.iter().map(|e| expr(e, &l)).collect()
        }
        Plan::NestedLoop { left, right, .. } | Plan::HashJoin { left, right, .. } => {
            let mut l = labels(left, q);
            l.extend(labels(right, q));
            l
        }
        Plan::Aggregate {
            input,
            group_by,
            aggs,
        } => {
            let l = labels(input, q);
            let mut out: Vec<String> = group_by.iter().map(|g| expr(g, &l)).collect();
            out.extend(aggs.iter().map(|a| agg(a, &l)));
            out
        }
        Plan::Window {
            input,
            partition,
            order,
            calls,
        } => {
            let mut l = labels(input, q);
            let over = window(partition, order, &l);
            let calls: Vec<String> = calls
                .iter()
                .map(|c| {
                    let over = match frame(&c.frame, &l) {
                        f if f.is_empty() => over.clone(),
                        f if over == "()" => format!("({f})"),
                        f => format!("{} {f})", over.trim_end_matches(')')),
                    };
                    format!("{} OVER {over}", window_call(c, &l))
                })
                .collect();
            l.extend(calls);
            l
        }
    }
}

/// A window definition as written after OVER.
fn window(partition: &[Expr], order: &[SortKey], l: &[String]) -> String {
    let mut parts = Vec::new();
    if !partition.is_empty() {
        let p: Vec<String> = partition.iter().map(|e| expr(e, l)).collect();
        parts.push(format!("PARTITION BY {}", p.join(", ")));
    }
    if !order.is_empty() {
        let o: Vec<String> = order.iter().map(|k| sort_key(k, l)).collect();
        parts.push(format!("ORDER BY {}", o.join(", ")));
    }
    format!("({})", parts.join(" "))
}

/// A frame other than the default one.
fn frame(f: &Frame, l: &[String]) -> String {
    if *f == Frame::default() {
        return String::new();
    }
    let bound = |b: &FrameBound, unbounded: &str| match b {
        FrameBound::Unbounded => format!("UNBOUNDED {unbounded}"),
        FrameBound::Preceding(e) => format!("{} PRECEDING", expr(e, l)),
        FrameBound::CurrentRow => "CURRENT ROW".to_owned(),
        FrameBound::Following(e) => format!("{} FOLLOWING", expr(e, l)),
    };
    format!(
        "{} BETWEEN {} AND {}",
        if f.rows { "ROWS" } else { "RANGE" },
        bound(&f.start, "PRECEDING"),
        bound(&f.end, "FOLLOWING")
    )
}

fn window_call(c: &WindowCall, l: &[String]) -> String {
    let name = match &c.func {
        WindowFunc::Agg(a) => return agg(a, l),
        WindowFunc::RowNumber => "row_number",
        WindowFunc::Rank => "rank",
        WindowFunc::DenseRank => "dense_rank",
        WindowFunc::PercentRank => "percent_rank",
        WindowFunc::CumeDist => "cume_dist",
        WindowFunc::Ntile => "ntile",
        WindowFunc::Lag => "lag",
        WindowFunc::Lead => "lead",
        WindowFunc::FirstValue => "first_value",
        WindowFunc::LastValue => "last_value",
        WindowFunc::NthValue => "nth_value",
    };
    let args: Vec<String> = c.args.iter().map(|a| expr(a, l)).collect();
    format!("{name}({})", args.join(", "))
}

fn agg(a: &AggCall, l: &[String]) -> String {
    let name = match a.func {
        AggFunc::CountStar => "count",
        AggFunc::Count => "count",
        AggFunc::Sum => "sum",
        AggFunc::Avg => "avg",
        AggFunc::Min => "min",
        AggFunc::Max => "max",
        AggFunc::BoolAnd => "bool_and",
        AggFunc::BoolOr => "bool_or",
        AggFunc::StringAgg => "string_agg",
        AggFunc::ArrayAgg => "array_agg",
        AggFunc::JsonAgg if a.ty == DataType::Jsonb => "jsonb_agg",
        AggFunc::JsonAgg => "json_agg",
        AggFunc::JsonObjectAgg if a.ty == DataType::Jsonb => "jsonb_object_agg",
        AggFunc::JsonObjectAgg => "json_object_agg",
    };
    let mut args = match &a.arg {
        Some(e) => expr(e, l),
        None => "*".to_owned(),
    };
    if let Some(s) = &a.separator {
        args = match a.func {
            AggFunc::JsonObjectAgg => format!("{}, {args}", expr(s, l)),
            _ => format!("{args}, {}", expr(s, l)),
        };
    }
    if !a.order.is_empty() {
        let keys: Vec<String> = a.order.iter().map(|k| sort_key(k, l)).collect();
        args.push_str(&format!(" ORDER BY {}", keys.join(", ")));
    }
    let distinct = if a.distinct { "DISTINCT " } else { "" };
    let filter = match &a.filter {
        Some(f) => format!(" FILTER (WHERE {})", expr(f, l)),
        None => String::new(),
    };
    format!("{name}({distinct}{args}){filter}")
}

/// A sort key as written in ORDER BY (only a non-default NULLS order is
/// shown).
fn sort_key(k: &SortKey, l: &[String]) -> String {
    let mut s = expr(&k.expr, l);
    if k.desc {
        s.push_str(" DESC");
    }
    if k.nulls_first != k.desc {
        s.push_str(if k.nulls_first {
            " NULLS FIRST"
        } else {
            " NULLS LAST"
        });
    }
    s
}

/// Conjuncts joined with AND (one without parentheses around the list).
fn conj(preds: &[Expr], l: &[String]) -> String {
    and_list(preds.iter().map(|p| expr(p, l)).collect())
}

fn and_list(parts: Vec<String>) -> String {
    if parts.len() == 1 {
        parts.into_iter().next().unwrap_or_default()
    } else {
        format!("({})", parts.join(" AND "))
    }
}

fn constant(v: &Value) -> String {
    match v {
        Value::Null => "NULL".to_owned(),
        Value::Int2(_) | Value::Int4(_) | Value::Int8(_) | Value::Bool(_) | Value::Numeric(_) => {
            format_value(v).unwrap_or_default()
        }
        _ => {
            let s = format_value(v).unwrap_or_default();
            format!("'{}'", s.replace('\'', "''"))
        }
    }
}

/// `e` as SQL, with columns named by `l`. Operators get parentheses, as in
/// PostgreSQL's deparsed expressions.
fn expr(e: &Expr, l: &[String]) -> String {
    let x = |e: &Expr| expr(e, l);
    match e {
        Expr::Const(v) => constant(v),
        Expr::Column(i) => l.get(*i).cloned().unwrap_or_else(|| format!("${i}")),
        Expr::Param(i) => format!("${}", i + 1),
        // A correlated subquery's parameter: a column of the outer row.
        Expr::OuterParam(i) => format!("$outer{}", i + 1),
        Expr::TxnStart => "now()".to_owned(),
        Expr::Session(c) => {
            let args: Vec<String> = c.args.iter().map(x).collect();
            format!("{}({})", c.name, args.join(", "))
        }
        Expr::Sequence(c) => {
            let name = c
                .target
                .iter()
                .map(|t| format!("'{}'::regclass", t.info.name));
            let args: Vec<String> = name.chain(c.args.iter().map(x)).collect();
            format!("{}({})", c.func.name(), args.join(", "))
        }
        Expr::Neg(a) => format!("(- {})", x(a)),
        Expr::Binary { op, l: a, r: b } => format!("({} {} {})", x(a), op.symbol(), x(b)),
        Expr::And(a, b) => format!("({} AND {})", x(a), x(b)),
        Expr::Or(a, b) => format!("({} OR {})", x(a), x(b)),
        Expr::Not(a) => format!("(NOT {})", x(a)),
        Expr::IsNull { arg, negated } => {
            let not = if *negated { " NOT" } else { "" };
            format!("({} IS{not} NULL)", x(arg))
        }
        Expr::Lookup { arg, from } => format!("{}({})", from.name, x(arg)),
        Expr::Cast { arg, to, .. } => format!("({})::{to}", x(arg)),
        Expr::Case { whens, otherwise } => {
            let mut s = "CASE".to_owned();
            for (w, t) in whens {
                s.push_str(&format!(" WHEN {} THEN {}", x(w), x(t)));
            }
            if let Some(o) = otherwise {
                s.push_str(&format!(" ELSE {}", x(o)));
            }
            s.push_str(" END");
            s
        }
        Expr::Like {
            arg,
            pattern,
            negated,
            case_insensitive,
        } => {
            let not = if *negated { "NOT " } else { "" };
            let op = if *case_insensitive { "ILIKE" } else { "LIKE" };
            format!("({} {not}{op} {})", x(arg), x(pattern))
        }
        Expr::Regex {
            arg,
            pattern,
            negated,
            case_insensitive,
            ..
        } => {
            let op = match (negated, case_insensitive) {
                (false, false) => "~",
                (false, true) => "~*",
                (true, false) => "!~",
                (true, true) => "!~*",
            };
            format!("({} {op} {})", x(arg), x(pattern))
        }
        Expr::InList { arg, list, negated } => {
            let not = if *negated { "NOT " } else { "" };
            let items: Vec<String> = list.iter().map(x).collect();
            format!("({} {not}IN ({}))", x(arg), items.join(", "))
        }
        Expr::Coalesce(args) => {
            let items: Vec<String> = args.iter().map(x).collect();
            format!("COALESCE({})", items.join(", "))
        }
        Expr::Func { func, args } => {
            let items: Vec<String> = args.iter().map(x).collect();
            match (func, items.as_slice()) {
                (Func::Any(op) | Func::All(op), [a, array]) => {
                    return format!("({a} {} {} ({array}))", op.symbol(), func.name());
                }
                (Func::ArrayItem, [a, i]) => return format!("({a})[{i}]"),
                (Func::ArrayCat, [a, b]) => return format!("({a} || {b})"),
                (Func::ArrayContains, [a, b]) => return format!("({a} @> {b})"),
                (Func::ArrayOverlap, [a, b]) => return format!("({a} && {b})"),
                (Func::ArrayOf, items) => return format!("ARRAY[{}]", items.join(", ")),
                _ => {}
            }
            format!("{}({})", func.name(), items.join(", "))
        }
        Expr::SubPlan(sp) => {
            let n = format!("{} {}", sub_label(sp), init_plan_number(sp));
            match &sp.kind {
                SubKind::Scalar => format!("({n})"),
                SubKind::Exists => format!("EXISTS({n})"),
                SubKind::Array => format!("ARRAY({n})"),
                SubKind::In(arg) => format!("({} IN ({n}))", x(arg)),
            }
        }
    }
}
