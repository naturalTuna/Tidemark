//! Row writes with everything that goes with them: NOT NULL and CHECK
//! constraints, index entries (unique indexes enforced), and foreign keys
//! in both directions, including referential actions on child rows.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use super::binder::{Binder, Rules, parse_expr};
use super::error::{Result, SqlError, code};
use super::exec::columns_of;
use super::expr::{CastMode, cast};
use super::ri::{self, FkIn};
use crate::access::btree::{BTree, entry_key_into};
use crate::access::heap::{self, HeapFile, TmResult};
use crate::access::toast::{Shrunk, Toast};
use crate::access::tuple::{Tid, deform_tuple, form_tuple};
use crate::buffer::BufferPool;
use crate::catalog::{Catalog, CatalogError, FkAction, IndexInfo, RelationInfo};
use crate::lock::LockMode;
use crate::txn::Transaction;
use crate::types::Value;

/// One table opened for writing.
pub struct TableWriter {
    pub table: RelationInfo,
    pub rules: Rules,
    heap: HeapFile,
    indexes: Vec<(IndexInfo, BTree)>,
    toast: Toast,
    /// The columns whose values stay in the row: those of indexes and
    /// foreign keys, which are read while pages are latched.
    pinned: Vec<bool>,
    /// The columns that indexes, constraints and foreign keys look at.
    checked: Vec<bool>,
    /// The columns whose values are needed only to make entries of inverted
    /// indexes: large ones are not read for an update that needs none.
    indexed: Vec<bool>,
    /// Entries of inverted indexes not inserted yet, by the place of the
    /// index in `indexes`; see [`Writer::finish`].
    pending: RefCell<Pending>,
}

#[derive(Default)]
struct Pending {
    entries: Vec<(usize, Vec<u8>)>,
    bytes: usize,
}

impl Pending {
    /// Bytes from which on they are inserted.
    const MOST: usize = 16 << 20;
}

/// Whether the index reads its column only when it gets a new entry.
fn lazy(x: &IndexInfo) -> bool {
    x.gin.is_some() && x.predicate.is_none()
}

impl TableWriter {
    fn open(
        cat: &Catalog,
        txn: &mut Transaction,
        table: &RelationInfo,
        rules: Rules,
    ) -> Result<Self> {
        let indexes = cat.table_indexes(txn, table)?;
        let width = table.columns.len();
        let mut pinned: Vec<bool> = (0..width)
            .map(|i| indexes.iter().any(|(x, _)| x.pins(i)))
            .collect();
        let keys = (rules.fk_out.iter().flat_map(|fk| &fk.cols))
            .chain(rules.fk_in.iter().flat_map(|fk| &fk.cols));
        for &c in keys {
            pinned[c] = true;
        }
        let mut checked = columns_of(width, rules.checks.iter().map(|(_, e)| e));
        for (i, c) in checked.iter_mut().enumerate() {
            *c |= pinned[i] || indexes.iter().any(|(x, _)| !lazy(x) && x.reads(i));
        }
        let indexed = (0..width)
            .map(|i| indexes.iter().any(|(x, _)| lazy(x) && x.reads(i)))
            .collect();
        Ok(Self {
            heap: HeapFile::open(table.rel, cat.pool().clone())?,
            toast: cat.open_toast(table),
            indexes,
            table: table.clone(),
            rules,
            pinned,
            checked,
            indexed,
            pending: RefCell::default(),
        })
    }

    /// Inserts the entries that were put off, in order: each row has keys
    /// all over such an index, many rows have some on each of its pages.
    fn insert_pending(&self, txn: &Transaction) -> Result<()> {
        let mut entries = std::mem::take(&mut *self.pending.borrow_mut()).entries;
        entries.sort_unstable();
        for of_index in entries.chunk_by_mut(|a, b| a.0 == b.0) {
            let (_, tree) = &self.indexes[of_index[0].0];
            for some in of_index.chunks_mut(1024) {
                txn.check_interrupt()?;
                let some: Vec<_> = some.iter_mut().map(|e| std::mem::take(&mut e.1)).collect();
                tree.insert_sorted(&some)?;
            }
        }
        Ok(())
    }

    /// Whether an update from `old` to `new`, both as stored, leaves the
    /// entries of the inverted index `idx` as they are. A large value not
    /// read counts as changed unless it is the same stored one.
    fn same_keys(&self, idx: &IndexInfo, old: &[Value], new: &[Value]) -> Result<bool> {
        for &c in &idx.columns {
            let i = usize::from(c) - 1;
            match (old.get(i), new.get(i)) {
                (Some(a), Some(b)) if a == b => {}
                (Some(Value::Stored(_)), _) | (_, Some(Value::Stored(_))) => return Ok(false),
                _ => {
                    return Ok(idx.gin_keys(&self.table, old)? == idx.gin_keys(&self.table, new)?);
                }
            }
        }
        Ok(true)
    }

    /// `row` with the large values read in the columns `wanted`.
    pub fn seen<'a>(&self, row: &'a [Value], wanted: &[bool]) -> Result<Cow<'a, [Value]>> {
        let wanted = |i| wanted.get(i) == Some(&true);
        Ok(self.toast.seen(&self.table.desc(), row, wanted)?)
    }

    /// The tuple for `row`, whose largest values are compressed or moved out
    /// first if it is long.
    fn form(&self, txn: &mut Transaction, row: &[Value]) -> Result<Formed> {
        let desc = self.table.desc();
        let xid = txn.write_xid()?;
        let short = self.toast.shrink(txn, &desc, row, |i| self.pinned[i])?;
        let tuple = {
            let row = short.as_ref().map_or(row, |s| &s.row);
            form_tuple(&desc, row, xid, txn.command_id())?
        };
        Ok(Formed { tuple, short })
    }
}

/// A row about to be stored.
struct Formed {
    tuple: Vec<u8>,
    /// The row as it is stored, if it had to be made shorter.
    short: Option<Shrunk>,
}

impl Formed {
    /// Takes back the values moved out for a row that was not stored.
    fn take_back(&self, txn: &mut Transaction, tw: &TableWriter) -> Result<()> {
        if let Some(s) = &self.short {
            tw.toast.take_back(txn, &s.written)?;
        }
        Ok(())
    }
}

/// Writes rows of one statement (tables opened on first use).
pub struct Writer<'a> {
    cat: &'a Catalog,
    pool: Arc<BufferPool>,
    tables: HashMap<u32, Rc<TableWriter>>,
}

impl<'a> Writer<'a> {
    pub fn new(cat: &'a Catalog) -> Self {
        Self {
            cat,
            pool: cat.pool().clone(),
            tables: HashMap::new(),
        }
    }

    /// Opens `table` with its rules (bound now if not given).
    pub fn table(
        &mut self,
        txn: &mut Transaction,
        table: &RelationInfo,
        rules: Option<Rules>,
    ) -> Result<Rc<TableWriter>> {
        if let Some(t) = self.tables.get(&table.oid) {
            return Ok(t.clone());
        }
        let rules = match rules {
            Some(r) => r,
            None => Binder::new(self.cat, txn).table_rules(table)?,
        };
        let t = Rc::new(TableWriter::open(self.cat, txn, table, rules)?);
        self.tables.insert(table.oid, t.clone());
        Ok(t)
    }

    fn add_index_entries(
        &self,
        txn: &mut Transaction,
        tw: &TableWriter,
        row: &[Value],
        tid: Tid,
    ) -> Result<()> {
        for (i, (idx, tree)) in tw.indexes.iter().enumerate() {
            if idx.gin.is_none() {
                self.cat
                    .insert_entry(txn, &tw.table, idx, tree, &tw.heap, row, tid)?;
                continue;
            }
            if !idx.covers(row)? {
                continue;
            }
            let mut p = tw.pending.borrow_mut();
            for key in idx.gin_keys(&tw.table, row)? {
                let mut entry = Vec::new();
                entry_key_into(&key, tid, &mut entry)?;
                p.bytes += entry.capacity() + size_of::<(usize, Vec<u8>)>();
                p.entries.push((i, entry));
            }
        }
        if tw.pending.borrow().bytes >= Pending::MOST {
            tw.insert_pending(txn)?;
        }
        Ok(())
    }

    /// Has to be called when the last row is written: the entries of
    /// inverted indexes are inserted together. Until then only the statement
    /// itself could miss them, and it does not look for what it wrote.
    pub fn finish(self, txn: &Transaction) -> Result<()> {
        self.tables.values().try_for_each(|t| t.insert_pending(txn))
    }

    pub fn insert(
        &mut self,
        txn: &mut Transaction,
        tw: &TableWriter,
        row: &[Value],
    ) -> Result<Tid> {
        check_row(&tw.table, &tw.rules, row)?;
        let t = tw.form(txn, row)?;
        let tid = tw.heap.insert_for(&t.tuple, txn)?;
        txn.count_insert(tw.table.oid);
        self.add_index_entries(txn, tw, row, tid)?;
        for fk in &tw.rules.fk_out {
            ri::check_reference(&self.pool, txn, &tw.table, fk, row)?;
        }
        Ok(tid)
    }

    /// Inserts `row` unless a row with the same key exists in one of the
    /// unique indexes `arbiters` (ON CONFLICT); returns that row's version.
    /// Other unique indexes fail as in a plain INSERT.
    ///
    /// Looking first avoids writing a version for every conflict. Another
    /// transaction can still insert the key between the look and our index
    /// entry; then our version is taken back and the search repeated
    /// (PostgreSQL's speculative insertion). PostgreSQL also lets others
    /// wait for just the speculative insertion; here they wait for our
    /// transaction, as after any insertion.
    pub fn insert_unless_conflict(
        &mut self,
        txn: &mut Transaction,
        tw: &TableWriter,
        arbiters: &[u32],
        row: &[Value],
    ) -> Result<Option<(Tid, Vec<u8>)>> {
        check_row(&tw.table, &tw.rules, row)?;
        'again: loop {
            txn.check_interrupt()?;
            for (idx, tree) in &tw.indexes {
                if arbiters.contains(&idx.oid)
                    && let Some(found) = self
                        .cat
                        .find_duplicate(txn, &tw.table, idx, tree, &tw.heap, row)?
                {
                    return Ok(Some(found));
                }
            }
            let t = tw.form(txn, row)?;
            let tid = tw.heap.insert_for(&t.tuple, txn)?;
            for (idx, tree) in &tw.indexes {
                match self
                    .cat
                    .insert_entry(txn, &tw.table, idx, tree, &tw.heap, row, tid)
                {
                    Ok(()) => {}
                    Err(CatalogError::UniqueViolation(_)) if arbiters.contains(&idx.oid) => {
                        tw.heap.undo_insert(tid, txn)?;
                        t.take_back(txn, tw)?;
                        continue 'again;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            txn.count_insert(tw.table.oid);
            for fk in &tw.rules.fk_out {
                ri::check_reference(&self.pool, txn, &tw.table, fk, row)?;
            }
            return Ok(None);
        }
    }

    /// Replaces the version at `tid` (whose values are `old`) by `new`,
    /// waiting for concurrent writers; see [`HeapFile::update_waiting`].
    /// Large values may be unread in both. Those of `old` have to be, for
    /// what `new` does not share with it is deleted.
    pub fn update(
        &mut self,
        txn: &mut Transaction,
        tw: &TableWriter,
        tid: Tid,
        old: &[Value],
        new: &[Value],
    ) -> Result<TmResult> {
        let (old_row, new_row) = (old, new);
        let (old, new) = (tw.seen(old, &tw.checked)?, tw.seen(new, &tw.checked)?);
        let (old, new) = (&*old, &*new);
        check_row(&tw.table, &tw.rules, new)?;
        let t = tw.form(txn, new_row)?;
        // HOT when no index key changes (PostgreSQL compares the indexed
        // columns' binary values; the encoded keys do the same here).
        let mut hot = true;
        for (idx, _) in &tw.indexes {
            // Nor may the row enter or leave a partial index.
            let covered = idx.covers(old)?;
            if covered != idx.covers(new)?
                || covered
                    && match idx.gin {
                        Some(_) => !tw.same_keys(idx, old, new)?,
                        None => {
                            Catalog::index_key(&tw.table, idx, old)?
                                != Catalog::index_key(&tw.table, idx, new)?
                        }
                    }
            {
                hot = false;
                break;
            }
        }
        let r = change_row(txn, tw, old, &mut |txn, holds_key| {
            tw.heap.update_unlocked(tid, &t.tuple, txn, hot, holds_key)
        })?;
        let TmResult::Ok(new_tid) = r else {
            t.take_back(txn, tw)?;
            return Ok(r);
        };
        let stored = t.short.as_ref().map_or(new_row, |s| &s.row);
        tw.toast.delete_unused(txn, old_row, Some(stored))?;
        txn.count_update(tw.table.oid);
        if hot && new_tid.blk == tid.blk {
            txn.count_hot_update(tw.table.oid);
        } else {
            self.add_index_entries(txn, tw, &tw.seen(new, &tw.indexed)?, new_tid)?;
        }
        for fk in &tw.rules.fk_in {
            if ri::key_changed(&fk.cols, old, new) {
                self.parent_changed(txn, tw, fk, old, Some(new))?;
            }
        }
        for fk in &tw.rules.fk_out {
            if ri::key_changed(&fk.cols, old, new) {
                ri::check_reference(&self.pool, txn, &tw.table, fk, new)?;
            }
        }
        Ok(r)
    }

    /// Deletes the version at `tid` (whose values are `old`, the large ones
    /// unread).
    pub fn delete(
        &mut self,
        txn: &mut Transaction,
        tw: &TableWriter,
        tid: Tid,
        old: &[Value],
    ) -> Result<TmResult> {
        let old_row = old;
        let old = &*tw.seen(old, &tw.checked)?;
        let r = change_row(txn, tw, old, &mut |txn, holds_key| {
            tw.heap.delete_unlocked(tid, txn, holds_key)
        })?;
        if let TmResult::Ok(_) = r {
            tw.toast.delete_unused(txn, old_row, None)?;
            txn.count_delete(tw.table.oid);
            for fk in &tw.rules.fk_in {
                self.parent_changed(txn, tw, fk, old, None)?;
            }
        }
        Ok(r)
    }

    /// A referenced key of `parent` was deleted (`new` is `None`) or
    /// changed: applies the foreign key's action to referencing rows.
    fn parent_changed(
        &mut self,
        txn: &mut Transaction,
        parent: &TableWriter,
        fk: &FkIn,
        old: &[Value],
        new: Option<&[Value]>,
    ) -> Result<()> {
        let children = ri::referencing_rows(&self.pool, txn, fk, old)?;
        if children.is_empty() {
            return Ok(());
        }
        let action = match new {
            Some(_) => fk.on_update,
            None => fk.on_delete,
        };
        if matches!(action, FkAction::NoAction | FkAction::Restrict) {
            return Err(ri::still_referenced(&parent.table, fk));
        }
        // The new key values for the child columns (SET DEFAULT computes
        // the child's defaults; CASCADE on update copies the new key).
        let set: Option<Vec<Value>> = match (action, new) {
            (FkAction::Cascade, None) => None,
            (FkAction::Cascade, Some(new)) => Some(
                fk.cols
                    .iter()
                    .zip(&fk.child_cols)
                    .map(|(&pc, &cc)| {
                        cast(
                            new[pc].clone(),
                            fk.child.columns[cc].ty,
                            CastMode::Assignment,
                        )
                    })
                    .collect::<Result<_>>()?,
            ),
            (FkAction::SetNull, _) => Some(vec![Value::Null; fk.child_cols.len()]),
            _ => Some(
                fk.child_cols
                    .iter()
                    .map(|&cc| self.default_value(txn, &fk.child, cc))
                    .collect::<Result<_>>()?,
            ),
        };
        let ctw = self.table(txn, &fk.child, None)?;
        // Like PostgreSQL's RI triggers, each action is a new command, so
        // it sees (and may change again) versions written by earlier ones.
        txn.next_command();
        for (tid, row) in children {
            self.act_on_child(txn, &ctw, fk, old, tid, row, set.as_deref())?;
        }
        Ok(())
    }

    /// Deletes a referencing child row (`set` is `None`) or sets its key
    /// columns to `set`. A child updated concurrently in the meantime is
    /// followed to its newest version, which is acted on if it still
    /// references the old key (as EvalPlanQual does for DML).
    #[allow(clippy::too_many_arguments)]
    fn act_on_child(
        &mut self,
        txn: &mut Transaction,
        ctw: &TableWriter,
        fk: &FkIn,
        parent_old: &[Value],
        mut tid: Tid,
        mut row: Vec<Value>,
        set: Option<&[Value]>,
    ) -> Result<()> {
        loop {
            let r = match set {
                None => self.delete(txn, ctw, tid, &row)?,
                Some(vals) => {
                    let mut new_row = row.clone();
                    for (&cc, v) in fk.child_cols.iter().zip(vals) {
                        new_row[cc] = v.clone();
                    }
                    // SET DEFAULT back to the removed key still references it.
                    if ri::references(fk, &ctw.seen(&new_row, &ctw.checked)?, parent_old) {
                        let parent = self.cat.lookup_oid(txn, fk.index.table)?;
                        let name = parent.map_or_else(String::new, |p| p.name);
                        return Err(ri::still_referenced_name(&name, fk));
                    }
                    self.update(txn, ctw, tid, &row, &new_row)?
                }
            };
            match r {
                TmResult::Updated { ctid, .. } => {
                    let Some(latest) = ctw.heap.latest_version(ctid, txn.tm())? else {
                        return Ok(());
                    };
                    let Some(t) = ctw.heap.fetch(latest)? else {
                        return Ok(());
                    };
                    let r = deform_tuple(&ctw.table.desc(), &t)?;
                    if !ri::references(fk, &ctw.seen(&r, &ctw.checked)?, parent_old) {
                        return Ok(());
                    }
                    (tid, row) = (latest, r);
                }
                TmResult::BeingModified(_) => {
                    return Err(SqlError::internal("row still being modified after waiting"));
                }
                _ => return Ok(()),
            }
        }
    }

    /// Column `col`'s DEFAULT value (NULL without one).
    fn default_value(&self, txn: &mut Transaction, t: &RelationInfo, col: usize) -> Result<Value> {
        let c = &t.columns[col];
        match &c.default {
            Some(text) => Binder::new(self.cat, txn)
                .bind_default(c, &parse_expr(text)?)?
                .eval(&[]),
            None => Ok(Value::Null),
        }
    }
}

/// The index whose keys stand for the rows of `table` in row locks: the
/// primary key, or else the oldest unique index on NOT NULL columns.
pub fn row_lock_index<'a>(
    table: &RelationInfo,
    indexes: impl Iterator<Item = &'a IndexInfo>,
) -> Option<&'a IndexInfo> {
    indexes
        .filter(|i| {
            i.unique
                && i.predicate.is_none()
                && i.columns.iter().all(|&c| {
                    table
                        .columns
                        .get(usize::from(c) - 1)
                        .is_some_and(|c| c.not_null)
                })
        })
        .min_by_key(|i| (!i.primary, i.oid))
}

/// Updates or deletes the row `old` with `attempt`, waiting for concurrent
/// writers (see [`HeapFile::delete_waiting`]) and for SELECT FOR UPDATE.
/// `attempt` is told whether the row's key lock is held. The lock is taken
/// only when some transaction locks rows, and only for the attempt: from
/// then on the row's xmax keeps others away.
fn change_row(
    txn: &mut Transaction,
    tw: &TableWriter,
    old: &[Value],
    attempt: &mut dyn FnMut(&mut Transaction, bool) -> heap::Result<Option<TmResult>>,
) -> Result<TmResult> {
    loop {
        let r = match attempt(txn, false)? {
            Some(r) => Some(r),
            None => match row_lock_index(&tw.table, tw.indexes.iter().map(|(i, _)| i)) {
                // Its rows cannot be locked.
                None => attempt(txn, true)?,
                Some(idx) => {
                    let key = Catalog::index_key(&tw.table, idx, old)?;
                    txn.lock_key(idx.rel, key.clone(), LockMode::RowShare)?;
                    let r = attempt(txn, true);
                    txn.unlock_key(idx.rel, key, LockMode::RowShare);
                    r?
                }
            },
        };
        let r = r.ok_or_else(|| SqlError::internal("row change without its key lock"))?;
        if let Some(r) = heap::resolve(r, txn)? {
            return Ok(r);
        }
    }
}

/// NOT NULL and CHECK constraints for a row about to be stored.
pub fn check_row(table: &RelationInfo, rules: &Rules, row: &[Value]) -> Result<()> {
    for &c in &rules.not_null {
        if row[c].is_null() {
            return Err(SqlError::new(
                code::NOT_NULL_VIOLATION,
                format!(
                    "null value in column \"{}\" of relation \"{}\" violates not-null constraint",
                    table.columns[c].name, table.name
                ),
            ));
        }
    }
    for (name, e) in &rules.checks {
        // Only FALSE fails; NULL passes.
        if e.eval(row)? == Value::Bool(false) {
            return Err(SqlError::new(
                code::CHECK_VIOLATION,
                format!(
                    "new row for relation \"{}\" violates check constraint \"{name}\"",
                    table.name
                ),
            ));
        }
    }
    Ok(())
}
