//! The window operator: reads its input, sorted by PARTITION BY and ORDER
//! BY, one partition at a time and appends the results of the window
//! functions to each row.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use super::error::{Result, SqlError, code};
use super::exec::{
    CHECK_EVERY, ExecEnv, Operator, Row, acc_init, acc_result, acc_row, compare_keys, eval_all,
    group_key,
};
use super::expr::Expr;
use super::plan::{AggCall, Frame, FrameBound, SortKey, WindowCall, WindowFunc};
use crate::types::Value;

pub(super) struct Window {
    input: Box<dyn Operator>,
    partition: Vec<Expr>,
    order: Vec<SortKey>,
    calls: Vec<WindowCall>,
    env: Arc<ExecEnv>,
    /// The first row of the next partition and its partition key.
    ahead: Option<(Vec<u8>, Row)>,
    done: bool,
    out: std::vec::IntoIter<Row>,
}

/// The rows of one partition in order, and which of them are peers (equal
/// in ORDER BY; all of them without one).
struct Partition {
    rows: Vec<Row>,
    /// For each row, its peer group in `peers`.
    group: Vec<usize>,
    /// The first row of each peer group, then the number of rows.
    peers: Vec<usize>,
}

impl Partition {
    fn new(rows: Vec<Row>, order: &[SortKey]) -> Result<Self> {
        let mut group = Vec::with_capacity(rows.len());
        let mut peers = Vec::new();
        let mut last: Option<Row> = None;
        for (i, r) in rows.iter().enumerate() {
            let keys = order
                .iter()
                .map(|k| k.expr.eval(r))
                .collect::<Result<Row>>()?;
            if !last.is_some_and(|l| compare_keys(&l, &keys, order) == Ordering::Equal) {
                peers.push(i);
            }
            last = Some(keys);
            group.push(peers.len() - 1);
        }
        peers.push(rows.len());
        Ok(Self { rows, group, peers })
    }

    /// The first row of row `i`'s peer group.
    fn peer_start(&self, i: usize) -> usize {
        self.peers[self.group[i]]
    }

    /// The end of row `i`'s peer group.
    fn peer_end(&self, i: usize) -> usize {
        self.peers[self.group[i] + 1]
    }
}

/// A frame with its offsets known.
struct Bounds {
    /// ROWS, not RANGE.
    by_row: bool,
    start: Bound,
    end: Bound,
}

enum Bound {
    Unbounded,
    /// Rows after the current one (before it if negative).
    At(i64),
}

impl Bounds {
    fn new(f: &Frame) -> Result<Self> {
        let offset = |e: &Expr, which: &str| match e.eval(&[])? {
            Value::Int8(n @ 0..) => Ok(n),
            Value::Int8(_) => Err(SqlError::new(
                code::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
                format!("frame {which} offset must not be negative"),
            )),
            _ => Err(SqlError::new(
                code::NULL_VALUE_NOT_ALLOWED,
                format!("frame {which} offset must not be null"),
            )),
        };
        let bound = |b: &FrameBound, which: &str| {
            Ok::<_, SqlError>(match b {
                FrameBound::Unbounded => Bound::Unbounded,
                FrameBound::CurrentRow => Bound::At(0),
                FrameBound::Preceding(e) => Bound::At(-offset(e, which)?),
                FrameBound::Following(e) => Bound::At(offset(e, which)?),
            })
        };
        Ok(Self {
            by_row: f.rows,
            start: bound(&f.start, "starting")?,
            end: bound(&f.end, "ending")?,
        })
    }

    /// The rows of row `i`'s frame, from the first to before the second.
    fn rows(&self, p: &Partition, i: usize) -> (usize, usize) {
        let n = p.rows.len();
        let clamp = |at: i64| usize::try_from(at.max(0)).unwrap_or(n).min(n);
        let start = match self.start {
            Bound::Unbounded => 0,
            Bound::At(_) if !self.by_row => p.peer_start(i),
            Bound::At(by) => clamp((i as i64).saturating_add(by)),
        };
        let end = match self.end {
            Bound::Unbounded => n,
            Bound::At(_) if !self.by_row => p.peer_end(i),
            Bound::At(by) => clamp((i as i64).saturating_add(by).saturating_add(1)),
        };
        (start, end.max(start))
    }
}

impl Window {
    pub fn new(
        input: Box<dyn Operator>,
        partition: Vec<Expr>,
        order: Vec<SortKey>,
        calls: Vec<WindowCall>,
        env: Arc<ExecEnv>,
    ) -> Self {
        Self {
            input,
            partition,
            order,
            calls,
            env,
            ahead: None,
            done: false,
            out: Vec::new().into_iter(),
        }
    }

    fn pull(&mut self) -> Result<Option<(Vec<u8>, Row)>> {
        let Some(row) = self.input.next()? else {
            self.done = true;
            return Ok(None);
        };
        let mut key = Vec::new();
        group_key(&eval_all(&self.partition, &row)?, &mut key);
        Ok(Some((key, row)))
    }

    /// The rows of the next partition.
    fn next_partition(&mut self) -> Result<Vec<Row>> {
        let first = match self.ahead.take() {
            Some(r) => Some(r),
            None if self.done => None,
            None => self.pull()?,
        };
        let Some((key, row)) = first else {
            return Ok(Vec::new());
        };
        let mut rows = vec![row];
        while let Some((k, row)) = self.pull()? {
            if k != key {
                self.ahead = Some((k, row));
                break;
            }
            rows.push(row);
        }
        Ok(rows)
    }

    /// `call` over each row's frame. A frame that only grew at its end
    /// adds the new rows to the last one's state; any other is computed
    /// from its first row.
    fn aggregate(&self, call: &AggCall, frame: &Bounds, p: &Partition) -> Result<Vec<Value>> {
        let mut out: Vec<Value> = Vec::with_capacity(p.rows.len());
        let mut acc = acc_init(call);
        let mut seen = HashSet::new();
        let (mut lo, mut hi) = (0, 0);
        let mut added = 0;
        for i in 0..p.rows.len() {
            let (start, end) = frame.rows(p, i);
            if (start, end) == (lo, hi)
                && let Some(last) = out.last()
            {
                out.push(last.clone());
                continue;
            }
            if start != lo || end < hi {
                acc = acc_init(call);
                hi = start;
            }
            lo = start;
            for row in &p.rows[hi..end] {
                added += 1;
                if added % CHECK_EVERY == 0 {
                    self.env.check()?;
                }
                acc_row(&mut acc, &mut seen, call, row)?;
            }
            hi = end;
            out.push(acc_result(acc.clone(), call)?);
        }
        Ok(out)
    }

    /// The results of `call` for each row of `p`.
    fn call(&self, call: &WindowCall, p: &Partition) -> Result<Vec<Value>> {
        let n = p.rows.len();
        let int = |i: usize| Value::Int8(i as i64);
        let frame = Bounds::new(&call.frame)?;
        if let WindowFunc::Agg(a) = &call.func {
            return self.aggregate(a, &frame, p);
        }
        (0..n)
            .map(|i| {
                Ok(match call.func {
                    WindowFunc::Agg(_) => return Err(SqlError::internal("aggregate window")),
                    WindowFunc::RowNumber => int(i + 1),
                    WindowFunc::Rank => int(p.peer_start(i) + 1),
                    WindowFunc::DenseRank => int(p.group[i] + 1),
                    WindowFunc::PercentRank if n == 1 => Value::Float8(0.0),
                    WindowFunc::PercentRank => {
                        Value::Float8(p.peer_start(i) as f64 / (n - 1) as f64)
                    }
                    WindowFunc::CumeDist => Value::Float8(p.peer_end(i) as f64 / n as f64),
                    // The number of buckets is read from the first row.
                    WindowFunc::Ntile => match arg_int(call, 0, &p.rows[0])? {
                        None => Value::Null,
                        Some(b) => Value::Int4(ntile(i, n, b)?),
                    },
                    WindowFunc::Lag | WindowFunc::Lead => {
                        let row = &p.rows[i];
                        let by = match call.args.len() {
                            1 => Some(1),
                            _ => arg_int(call, 1, row)?,
                        };
                        let Some(by) = by else {
                            return Ok(Value::Null);
                        };
                        let by = i64::from(by);
                        let at = match call.func {
                            WindowFunc::Lag => i as i64 - by,
                            _ => i as i64 + by,
                        };
                        match usize::try_from(at).ok().and_then(|at| p.rows.get(at)) {
                            Some(r) => arg(call, 0, r)?,
                            None if call.args.len() > 2 => arg(call, 2, row)?,
                            None => Value::Null,
                        }
                    }
                    WindowFunc::FirstValue | WindowFunc::LastValue | WindowFunc::NthValue => {
                        let (start, end) = frame.rows(p, i);
                        let at = match call.func {
                            WindowFunc::FirstValue => Some(start),
                            WindowFunc::LastValue => end.checked_sub(1),
                            _ => match arg_int(call, 1, &p.rows[i])? {
                                None => None,
                                Some(k @ 1..) => Some(start + k as usize - 1),
                                Some(_) => {
                                    return Err(SqlError::new(
                                        code::INVALID_ARGUMENT_FOR_NTH_VALUE,
                                        "argument of nth_value must be greater than zero",
                                    ));
                                }
                            },
                        };
                        match at.filter(|at| (start..end).contains(at)) {
                            Some(at) => arg(call, 0, &p.rows[at])?,
                            None => Value::Null,
                        }
                    }
                })
            })
            .collect()
    }
}

/// Argument `i` of `call` for `row`.
fn arg(call: &WindowCall, i: usize, row: &[Value]) -> Result<Value> {
    match call.args.get(i) {
        Some(e) => e.eval(row),
        None => Err(SqlError::internal("window function argument")),
    }
}

fn arg_int(call: &WindowCall, i: usize, row: &[Value]) -> Result<Option<i32>> {
    match arg(call, i, row)? {
        Value::Null => Ok(None),
        Value::Int4(n) => Ok(Some(n)),
        _ => Err(SqlError::internal("window function argument type")),
    }
}

/// The bucket of row `i` of `n` rows divided into `buckets`, the first ones
/// being a row larger if they do not divide evenly.
fn ntile(i: usize, n: usize, buckets: i32) -> Result<i32> {
    let b = match usize::try_from(buckets) {
        Ok(b) if b > 0 => b,
        _ => {
            return Err(SqlError::new(
                code::INVALID_ARGUMENT_FOR_NTILE,
                "argument of ntile must be greater than zero",
            ));
        }
    };
    let (size, larger) = (n / b, n % b);
    let in_larger = larger * (size + 1);
    let at = if i < in_larger {
        i / (size + 1)
    } else {
        larger + (i - in_larger) / size
    };
    Ok(at as i32 + 1)
}

impl Operator for Window {
    fn next(&mut self) -> Result<Option<Row>> {
        if let Some(r) = self.out.next() {
            return Ok(Some(r));
        }
        let rows = self.next_partition()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut p = Partition::new(rows, &self.order)?;
        let mut results = Vec::with_capacity(self.calls.len());
        for c in &self.calls {
            self.env.check()?;
            results.push(self.call(c, &p)?);
        }
        for r in results {
            for (row, v) in p.rows.iter_mut().zip(r) {
                row.push(v);
            }
        }
        self.out = p.rows.into_iter();
        Ok(self.out.next())
    }
}
