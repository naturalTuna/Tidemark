//! The window operator: reads its input, sorted by PARTITION BY and ORDER
//! BY, one partition at a time and appends the results of the window
//! functions to each row.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use super::error::{Result, SqlError};
use super::exec::{
    CHECK_EVERY, ExecEnv, Operator, Row, acc_init, acc_result, acc_row, compare_keys, eval_all,
    group_key,
};
use super::expr::Expr;
use super::plan::{AggCall, SortKey, WindowCall, WindowFunc};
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
    fn aggregate(&self, call: &AggCall, p: &Partition) -> Result<Vec<Value>> {
        let mut out: Vec<Value> = Vec::with_capacity(p.rows.len());
        let mut acc = acc_init(call);
        let mut seen = HashSet::new();
        let (mut lo, mut hi) = (0, 0);
        let mut added = 0;
        for i in 0..p.rows.len() {
            let (start, end) = (0, p.peer_end(i));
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
        if let WindowFunc::Agg(a) = &call.func {
            return self.aggregate(a, p);
        }
        (0..n)
            .map(|i| {
                Ok(match call.func {
                    WindowFunc::Agg(_) => return Err(SqlError::internal("aggregate window")),
                    WindowFunc::RowNumber => int(i + 1),
                    WindowFunc::Rank => int(p.peer_start(i) + 1),
                    WindowFunc::DenseRank => int(p.group[i] + 1),
                })
            })
            .collect()
    }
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
