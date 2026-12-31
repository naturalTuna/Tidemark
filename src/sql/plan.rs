//! Query plans. The binder builds a logical tree from these nodes (scans
//! with no index, joins as nested loops, filters as separate nodes); the
//! planner rewrites it (filters pushed into scans, index scans, hash
//! joins). Every node outputs rows of a fixed width; expressions refer to
//! the columns of their input row (for joins, left columns then right).

use std::ops::Bound;
use std::sync::Arc;

use super::error::Result;
use super::expr::{Expr, SubPlan};
use super::json::Expand;
use super::spill::SharedRows;
use crate::access::gin;
use crate::access::tuple::Tid;
use crate::catalog::{IndexInfo, RelationInfo};
use crate::storage::page::BlockNumber;
use crate::storage::slotted::SlotId;
use crate::types::{DataType, Value};

/// A result column: name and type (RowDescription).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutCol {
    pub name: String,
    pub ty: DataType,
    /// A catalog's column of PostgreSQL's type "char": text here, but
    /// clients are told, as asyncpg compares its values with bytes.
    pub one_char: bool,
}

impl OutCol {
    pub fn new(name: impl Into<String>, ty: DataType) -> Self {
        Self {
            name: name.into(),
            ty,
            one_char: false,
        }
    }

    /// The type clients are told.
    pub fn oid(&self) -> u32 {
        match self.one_char {
            true => 18,
            false => self.ty.oid(),
        }
    }
}

/// The lower and upper bound (encoded key prefixes) of a range of an index.
pub type KeyRange = (Bound<Vec<u8>>, Bound<Vec<u8>>);

/// Whether something above an index scan relies on the order of its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOrder {
    /// Nothing does.
    Any,
    /// The rows must come in the order of the index.
    Forward,
    /// In the reverse order.
    Backward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    /// Left outer join: unmatched left rows get NULLs on the right.
    Left,
    /// Unmatched right rows get NULLs on the left.
    Right,
    /// Both.
    Full,
}

impl JoinKind {
    /// Whether unmatched left rows are kept.
    pub fn keeps_left(self) -> bool {
        matches!(self, JoinKind::Left | JoinKind::Full)
    }

    /// Whether unmatched right rows are kept.
    pub fn keeps_right(self) -> bool {
        matches!(self, JoinKind::Right | JoinKind::Full)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    CountStar,
    Count,
    /// sum(int4) is int8; sum(float8) is float8.
    Sum,
    /// avg(float8) only until NUMERIC exists.
    Avg,
    Min,
    Max,
    /// bool_and() and every(); bool_or().
    BoolAnd,
    BoolOr,
    /// string_agg(text, separator)
    StringAgg,
    /// Its argument is the element in text form.
    ArrayAgg,
    /// json_agg() and, by the type of the result, jsonb_agg().
    JsonAgg,
    /// json_object_agg() and jsonb_object_agg(); the key, as text, is the
    /// separator.
    JsonObjectAgg,
}

impl AggFunc {
    /// Whether its result is put together of all the values.
    pub fn collects(self) -> bool {
        matches!(
            self,
            AggFunc::StringAgg | AggFunc::ArrayAgg | AggFunc::JsonAgg | AggFunc::JsonObjectAgg
        )
    }
}

/// One aggregate computed per group.
#[derive(Debug, Clone, PartialEq)]
pub struct AggCall {
    pub func: AggFunc,
    /// Argument over the aggregate's input row (`None` for count(*)).
    pub arg: Option<Expr>,
    pub distinct: bool,
    /// Result type.
    pub ty: DataType,
    /// string_agg's separator, over the same row.
    pub separator: Option<Expr>,
    /// FILTER (WHERE ...): only rows for which it is true are aggregated.
    pub filter: Option<Expr>,
    /// ORDER BY inside the call, where the order shows (string_agg).
    pub order: Vec<SortKey>,
}

impl AggCall {
    /// Every expression of the call, over the aggregate's input row.
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.arg
            .iter()
            .chain(&self.separator)
            .chain(self.order.iter().map(|k| &k.expr))
            .chain(&self.filter)
    }

    /// The same, to change.
    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.arg
            .iter_mut()
            .chain(&mut self.separator)
            .chain(self.order.iter_mut().map(|k| &mut k.expr))
            .chain(&mut self.filter)
    }
}

/// What a window call computes.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowFunc {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    /// ntile(buckets)
    Ntile,
    /// lag(value [, offset [, default]]) and lead()
    Lag,
    Lead,
    FirstValue,
    LastValue,
    /// nth_value(value, n)
    NthValue,
    /// An aggregate of the rows in the frame.
    Agg(Box<AggCall>),
}

/// One end of a window frame. Offsets are constants for the statement.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameBound {
    /// UNBOUNDED PRECEDING or UNBOUNDED FOLLOWING, whichever its end allows.
    Unbounded,
    Preceding(Expr),
    CurrentRow,
    Following(Expr),
}

/// The rows of its partition a call sees for a row.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// ROWS: the bounds count rows. Otherwise (RANGE) there are no offsets
    /// and the current row stands for all of its peers.
    pub rows: bool,
    pub start: FrameBound,
    pub end: FrameBound,
}

impl Default for Frame {
    /// RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
    fn default() -> Self {
        Self {
            rows: false,
            start: FrameBound::Unbounded,
            end: FrameBound::CurrentRow,
        }
    }
}

impl Frame {
    /// The offsets of the two bounds.
    pub fn offsets(&self) -> impl Iterator<Item = &Expr> {
        [&self.start, &self.end]
            .into_iter()
            .filter_map(|b| match b {
                FrameBound::Preceding(e) | FrameBound::Following(e) => Some(e),
                _ => None,
            })
    }

    pub fn offsets_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        [&mut self.start, &mut self.end]
            .into_iter()
            .filter_map(|b| match b {
                FrameBound::Preceding(e) | FrameBound::Following(e) => Some(e),
                _ => None,
            })
    }
}

/// One window function call, computed for each row.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowCall {
    pub func: WindowFunc,
    /// Arguments over the window's input row.
    pub args: Vec<Expr>,
    pub frame: Frame,
    /// Result type.
    pub ty: DataType,
}

impl WindowCall {
    /// Every expression of the call, over the window's input row.
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        let agg = match &self.func {
            WindowFunc::Agg(a) => Some(a.exprs()),
            _ => None,
        };
        self.args
            .iter()
            .chain(self.frame.offsets())
            .chain(agg.into_iter().flatten())
    }

    /// The same, to change.
    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        let agg = match &mut self.func {
            WindowFunc::Agg(a) => Some(a.exprs_mut()),
            _ => None,
        };
        self.args
            .iter_mut()
            .chain(self.frame.offsets_mut())
            .chain(agg.into_iter().flatten())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SortKey {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
}

/// What SELECT ... FOR UPDATE does about a row someone else has locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowWait {
    Wait,
    /// NOWAIT
    Fail,
    /// SKIP LOCKED
    Skip,
}

/// A set-returning function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableFunc {
    /// generate_series(start, stop [, step]) of int4 or of int8
    Series,
    /// unnest(array)
    Unnest,
    /// generate_subscripts(array, dimension)
    Subscripts,
    /// information_schema._pg_expandarray(array): rows `(element,position)`
    /// as text.
    Expand,
    /// json_array_elements(), jsonb_each() and the like.
    Json(Expand),
}

/// A set-returning function in a select list.
#[derive(Debug, Clone, PartialEq)]
pub struct SetCall {
    pub func: TableFunc,
    pub args: Vec<Expr>,
}

impl TableFunc {
    pub fn name(self) -> &'static str {
        match self {
            TableFunc::Series => "generate_series",
            TableFunc::Unnest => "unnest",
            TableFunc::Subscripts => "generate_subscripts",
            TableFunc::Expand => "_pg_expandarray",
            TableFunc::Json(Expand::Items { text: false }) => "json_array_elements",
            TableFunc::Json(Expand::Items { text: true }) => "json_array_elements_text",
            TableFunc::Json(Expand::Members { text: false }) => "json_each",
            TableFunc::Json(Expand::Members { text: true }) => "json_each_text",
            TableFunc::Json(Expand::Keys) => "json_object_keys",
        }
    }

    /// The number of columns of its rows.
    pub fn width(self) -> usize {
        match self {
            TableFunc::Json(Expand::Members { .. }) => 2,
            _ => 1,
        }
    }

    /// The name of its only column, if it has one of its own.
    pub fn column(self) -> Option<&'static str> {
        match self {
            TableFunc::Json(Expand::Items { .. }) => Some("value"),
            _ => None,
        }
    }
}

/// A TID as a column value.
pub fn tid_value(tid: Tid) -> Value {
    Value::Int8((i64::from(tid.blk.0) << 16) | i64::from(tid.slot.0))
}

/// The TID in a column written by [`tid_value`].
pub fn tid_of(v: &Value) -> Option<Tid> {
    match v {
        Value::Int8(n) => Some(Tid {
            blk: BlockNumber(u32::try_from(n >> 16).ok()?),
            slot: SlotId((n & 0xffff) as u16),
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Sequential scan of a table's visible rows; output = its columns.
    Scan {
        table: Arc<RelationInfo>,
        filter: Option<Expr>,
    },
    /// Rows found through `index` in `ranges` of keys (disjoint and in key
    /// order; several for `column IN (...)`); `filter` rechecks the whole
    /// predicate.
    IndexScan {
        table: Arc<RelationInfo>,
        index: Arc<IndexInfo>,
        ranges: Vec<KeyRange>,
        order: ScanOrder,
        filter: Option<Expr>,
    },
    /// Rows found through the inverted index `index`; `filter` rechecks the
    /// whole predicate. `query` is `None` until the values it depends on are
    /// known; a scan opened without them reads the table.
    GinScan {
        table: Arc<RelationInfo>,
        index: Arc<IndexInfo>,
        query: Option<gin::Query>,
        filter: Option<Expr>,
    },
    /// Constant rows (VALUES, or one empty row for SELECT without FROM).
    Values {
        rows: Vec<Vec<Expr>>,
        width: usize,
    },
    /// The rows of a function, whose arguments read no columns.
    Function {
        func: TableFunc,
        args: Vec<Expr>,
    },
    Filter {
        input: Box<Plan>,
        pred: Expr,
    },
    Project {
        input: Box<Plan>,
        exprs: Vec<Expr>,
    },
    /// `on` is evaluated over the joined row (left ++ right).
    NestedLoop {
        left: Box<Plan>,
        right: Box<Plan>,
        kind: JoinKind,
        on: Option<Expr>,
    },
    /// Equi-join building a hash table on the right input. Keys are
    /// evaluated over each side's own row; `residual` over the joined row.
    HashJoin {
        left: Box<Plan>,
        right: Box<Plan>,
        kind: JoinKind,
        left_keys: Vec<Expr>,
        right_keys: Vec<Expr>,
        residual: Option<Expr>,
    },
    /// Output = group-by values then aggregate results.
    Aggregate {
        input: Box<Plan>,
        group_by: Vec<Expr>,
        aggs: Vec<AggCall>,
    },
    /// The input's columns, then the results of `calls`. The input comes
    /// sorted by `partition` and then `order`.
    Window {
        input: Box<Plan>,
        partition: Vec<Expr>,
        order: Vec<SortKey>,
        calls: Vec<WindowCall>,
    },
    /// The input's columns, then a column for each of `calls`: as many rows
    /// for an input row as the call with the most, the others' then NULL
    /// (PostgreSQL's ProjectSet).
    ProjectSet {
        input: Box<Plan>,
        calls: Vec<SetCall>,
        /// A row for which the calls give none stays, with NULLs (a LEFT
        /// JOIN with a function of its columns).
        outer: bool,
    },
    Sort {
        input: Box<Plan>,
        keys: Vec<SortKey>,
        /// Only this many rows are wanted (LIMIT): the others need not be
        /// kept.
        top: Option<u64>,
    },
    Distinct {
        input: Box<Plan>,
    },
    Limit {
        input: Box<Plan>,
        limit: Option<u64>,
        offset: u64,
    },
    /// UNION ALL: the rows of each input in turn (all of the same width).
    Append {
        inputs: Vec<Plan>,
    },
    /// The rows of a table scan (`input`) with one more column: the row's
    /// TID as [`tid_value`].
    TidScan {
        input: Box<Plan>,
    },
    /// SELECT ... FOR UPDATE: locks each row of `table` that comes in (its
    /// TID is the last column) and returns the first `exprs.len()` columns.
    /// If a concurrent transaction changed the row, `filter` and `exprs`
    /// are evaluated on its newest version instead.
    LockRows {
        input: Box<Plan>,
        table: Arc<RelationInfo>,
        /// The unique indexes whose keys are locked.
        indexes: Vec<IndexInfo>,
        filter: Option<Expr>,
        exprs: Vec<Expr>,
        wait: RowWait,
    },
    /// INTERSECT or EXCEPT [ALL]: rows compared as DISTINCT does (NULLs are
    /// equal), in the left input's order.
    SetOp {
        left: Box<Plan>,
        right: Box<Plan>,
        except: bool,
        all: bool,
    },
    /// WITH RECURSIVE: the rows of `base`, then of `step` run again over
    /// the rows the previous round produced (the [`Plan::WorkTable`] with
    /// the same `id` inside it), until a round produces none. `distinct`
    /// (UNION) drops rows already produced.
    RecursiveUnion {
        base: Box<Plan>,
        step: Box<Plan>,
        id: usize,
        distinct: bool,
    },
    /// The recursive CTE `name` inside its recursive term: the previous
    /// round's rows, set before each round (`None` in the plan as bound).
    WorkTable {
        id: usize,
        name: String,
        columns: Vec<String>,
        rows: Option<SharedRows>,
    },
}

impl Plan {
    /// Number of columns in each output row.
    pub fn width(&self) -> usize {
        match self {
            Plan::Scan { table, .. }
            | Plan::IndexScan { table, .. }
            | Plan::GinScan { table, .. } => table.columns.len(),
            Plan::Values { width, .. } => *width,
            Plan::Function { func, .. } => func.width(),
            Plan::Filter { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Distinct { input }
            | Plan::Limit { input, .. } => input.width(),
            Plan::Project { exprs, .. } => exprs.len(),
            Plan::NestedLoop { left, right, .. } | Plan::HashJoin { left, right, .. } => {
                left.width() + right.width()
            }
            Plan::Aggregate { group_by, aggs, .. } => group_by.len() + aggs.len(),
            Plan::Append { inputs } => inputs.first().map_or(0, Plan::width),
            Plan::TidScan { input } => input.width() + 1,
            Plan::Window { input, calls, .. } => input.width() + calls.len(),
            Plan::ProjectSet { input, calls, .. } => {
                input.width() + calls.iter().map(|c| c.func.width()).sum::<usize>()
            }
            Plan::LockRows { exprs, .. } => exprs.len(),
            Plan::SetOp { left, .. } => left.width(),
            Plan::RecursiveUnion { base, .. } => base.width(),
            Plan::WorkTable { columns, .. } => columns.len(),
        }
    }
    /// The direct inputs of this node.
    pub fn inputs(&self) -> Vec<&Plan> {
        match self {
            Plan::Scan { .. }
            | Plan::IndexScan { .. }
            | Plan::GinScan { .. }
            | Plan::Values { .. }
            | Plan::Function { .. }
            | Plan::WorkTable { .. } => Vec::new(),
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::Aggregate { input, .. }
            | Plan::Window { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Distinct { input }
            | Plan::TidScan { input }
            | Plan::LockRows { input, .. }
            | Plan::Limit { input, .. } => vec![input],
            Plan::NestedLoop { left, right, .. }
            | Plan::HashJoin { left, right, .. }
            | Plan::SetOp { left, right, .. } => {
                vec![left, right]
            }
            Plan::RecursiveUnion { base, step, .. } => vec![base, step],
            Plan::Append { inputs } => inputs.iter().collect(),
        }
    }

    /// The direct inputs of this node, to change.
    pub fn inputs_mut(&mut self) -> Vec<&mut Plan> {
        match self {
            Plan::Scan { .. }
            | Plan::IndexScan { .. }
            | Plan::GinScan { .. }
            | Plan::Values { .. }
            | Plan::Function { .. }
            | Plan::WorkTable { .. } => Vec::new(),
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::Aggregate { input, .. }
            | Plan::Window { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Distinct { input }
            | Plan::TidScan { input }
            | Plan::LockRows { input, .. }
            | Plan::Limit { input, .. } => vec![input],
            Plan::NestedLoop { left, right, .. }
            | Plan::HashJoin { left, right, .. }
            | Plan::SetOp { left, right, .. } => {
                vec![left, right]
            }
            Plan::RecursiveUnion { base, step, .. } => vec![base, step],
            Plan::Append { inputs } => inputs.iter_mut().collect(),
        }
    }

    /// Calls `f` on this node and its inputs, in pre-order (not on the
    /// plans of subqueries).
    pub fn walk(&self, f: &mut dyn FnMut(&Plan)) {
        f(self);
        for i in self.inputs() {
            i.walk(f);
        }
    }

    /// Calls `f` on every subquery in the expressions of this plan and its
    /// inputs (not those nested in a subquery's own plan).
    pub fn for_each_subplan(
        &mut self,
        f: &mut dyn FnMut(&mut SubPlan) -> Result<()>,
    ) -> Result<()> {
        self.for_each_expr(&mut |e| e.for_each_subplan(&mut *f))
    }

    /// Calls `f` on every expression of this plan and its inputs.
    pub fn for_each_expr(&mut self, f: &mut dyn FnMut(&mut Expr) -> Result<()>) -> Result<()> {
        let opt = |e: &mut Option<Expr>, f: &mut dyn FnMut(&mut Expr) -> Result<()>| match e {
            Some(e) => f(e),
            None => Ok(()),
        };
        match self {
            Plan::Scan { filter, .. }
            | Plan::IndexScan { filter, .. }
            | Plan::GinScan { filter, .. } => opt(filter, f),
            Plan::Values { rows, .. } => rows.iter_mut().flatten().try_for_each(f),
            Plan::Function { args, .. } => args.iter_mut().try_for_each(f),
            Plan::Filter { input, pred } => {
                f(pred)?;
                input.for_each_expr(f)
            }
            Plan::Project { input, exprs } => {
                exprs.iter_mut().try_for_each(&mut *f)?;
                input.for_each_expr(f)
            }
            Plan::NestedLoop {
                left, right, on, ..
            } => {
                opt(on, f)?;
                left.for_each_expr(f)?;
                right.for_each_expr(f)
            }
            Plan::HashJoin {
                left,
                right,
                left_keys,
                right_keys,
                residual,
                ..
            } => {
                left_keys.iter_mut().try_for_each(&mut *f)?;
                right_keys.iter_mut().try_for_each(&mut *f)?;
                opt(residual, f)?;
                left.for_each_expr(f)?;
                right.for_each_expr(f)
            }
            Plan::Aggregate {
                input,
                group_by,
                aggs,
            } => {
                group_by.iter_mut().try_for_each(&mut *f)?;
                for a in aggs {
                    a.exprs_mut().try_for_each(&mut *f)?;
                }
                input.for_each_expr(f)
            }
            Plan::Window {
                input,
                partition,
                order,
                calls,
            } => {
                partition.iter_mut().try_for_each(&mut *f)?;
                for k in order {
                    f(&mut k.expr)?;
                }
                for c in calls {
                    c.exprs_mut().try_for_each(&mut *f)?;
                }
                input.for_each_expr(f)
            }
            Plan::ProjectSet { input, calls, .. } => {
                calls
                    .iter_mut()
                    .flat_map(|c| &mut c.args)
                    .try_for_each(&mut *f)?;
                input.for_each_expr(f)
            }
            Plan::Sort { input, keys, .. } => {
                for k in keys {
                    f(&mut k.expr)?;
                }
                input.for_each_expr(f)
            }
            Plan::Distinct { input } | Plan::Limit { input, .. } | Plan::TidScan { input } => {
                input.for_each_expr(f)
            }
            Plan::LockRows {
                input,
                filter,
                exprs,
                ..
            } => {
                input.for_each_expr(f)?;
                opt(filter, f)?;
                exprs.iter_mut().try_for_each(f)
            }
            Plan::Append { inputs } => inputs.iter_mut().try_for_each(|i| i.for_each_expr(f)),
            Plan::SetOp { left, right, .. } => {
                left.for_each_expr(f)?;
                right.for_each_expr(f)
            }
            Plan::RecursiveUnion { base, step, .. } => {
                base.for_each_expr(f)?;
                step.for_each_expr(f)
            }
            Plan::WorkTable { .. } => Ok(()),
        }
    }
}
