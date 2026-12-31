//! Catalog changes of ALTER TABLE. The caller holds AccessExclusive on the
//! table and has checked [`Catalog::snapshot_is_current`].

use super::schema::*;
use super::{
    Catalog, CatalogError, Column, ConstraintInfo, IndexInfo, RelationInfo, Result, View,
    attribute_row, int,
};
use crate::access::heap::HeapFile;
use crate::access::tuple::{MAX_ATTRS, Tid, TupleError, deform_tuple, form_tuple};
use crate::access::visibility::Me;
use crate::storage::backend::RelFileId;
use crate::txn::{Snapshot, Transaction};
use crate::types::{DataType, Value};

/// Called with each row of a table.
type RowVisitor<'a, E> = dyn FnMut(&mut Transaction, Vec<Value>) -> std::result::Result<(), E> + 'a;

impl Catalog {
    /// Whether `txn`'s snapshot sees the latest definition of the table
    /// `oid`. Once it changes the catalogs it reads them with its snapshot,
    /// and under Snapshot Isolation that may be older than a change
    /// committed since.
    pub fn snapshot_is_current(&self, txn: &mut Transaction, oid: u32) -> Result<bool> {
        let (own, latest) = (View::of(txn), self.latest(txn));
        Ok(self.load_oid(&own, oid)? == self.load_oid(&latest, oid)?
            && self.load_indexes(&own, oid)? == self.load_indexes(&latest, oid)?
            && self.load_constraints(&own, oid)? == self.load_constraints(&latest, oid)?
            && self.load_referencing(&own, oid)? == self.load_referencing(&latest, oid)?)
    }

    /// A fresh snapshot, and `txn` as a reader with it: the latest committed
    /// rows and its own.
    pub fn latest_view(&self, txn: &mut Transaction) -> (Snapshot, Me) {
        let v = self.latest(txn);
        (v.snap, v.me)
    }

    /// Makes the chunk table of the table `oid` if its columns have come to
    /// need one.
    fn ensure_toast(&self, txn: &mut Transaction, oid: u32) -> Result<()> {
        if let Some(t) = self.latest_relation(txn, oid)?
            && t.lacks_toast()
        {
            self.create_toast(txn, &t)?;
        }
        Ok(())
    }

    /// Calls `f` on every live row of a table's file `rel`, which nobody
    /// else is changing.
    pub fn for_each_live<E: From<CatalogError>>(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        f: &mut RowVisitor<'_, E>,
    ) -> std::result::Result<(), E> {
        let v = self.latest(txn);
        let desc = table.desc();
        let heap = HeapFile::open(table.rel, self.pool.clone()).map_err(CatalogError::from)?;
        let toast = self.open_toast(table);
        let rows = heap
            .scan_mvcc(v.snap, v.me, self.tm.as_ref())
            .map_err(CatalogError::from)?;
        for (n, r) in rows.enumerate() {
            if n % 1024 == 0 {
                txn.check_interrupt().map_err(CatalogError::from)?;
            }
            let mut row = deform_tuple(&desc, &r.map_err(CatalogError::from)?.1)
                .map_err(CatalogError::from)?;
            toast
                .read_columns(&desc, &mut row, |_| true)
                .map_err(CatalogError::from)?;
            f(txn, row)?;
        }
        Ok(())
    }

    /// Puts `row` in the place of the catalog row at `tid`.
    pub(super) fn replace_row(
        &self,
        txn: &mut Transaction,
        table: RelFileId,
        tid: Tid,
        row: &[Value],
        what: &str,
    ) -> Result<()> {
        self.delete_row(txn, table, tid)?;
        self.insert_row_checked(txn, table, row, what)?;
        Ok(())
    }

    /// The rows of a system table whose index `idx` starts with `oid`.
    pub(super) fn rows_of(
        &self,
        txn: &mut Transaction,
        idx: RelFileId,
        oid: u32,
    ) -> Result<Vec<(Tid, Vec<Value>)>> {
        let v = self.latest(txn);
        self.lookup_in(&v, idx, &[DataType::Int8], &[Value::Int8(i64::from(oid))])
    }

    /// Changes the sys_class row of relation `oid`.
    pub(super) fn change_class(
        &self,
        txn: &mut Transaction,
        oid: u32,
        what: &str,
        f: impl FnOnce(&mut Vec<Value>),
    ) -> Result<()> {
        let rows = self.rows_of(txn, SYS_CLASS_OID_INDEX, oid)?;
        let [(tid, row)] = rows.as_slice() else {
            return Err(CatalogError::Corrupt("relation without one sys_class row"));
        };
        let mut row = row.clone();
        f(&mut row);
        self.replace_row(txn, SYS_CLASS, *tid, &row, what)
    }

    /// Renames `table` to `name`, which must be free.
    pub fn rename_table(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        name: &str,
    ) -> Result<()> {
        self.change_class(txn, table.oid, name, |row| {
            row[1] = Value::Text(name.to_owned());
        })?;
        txn.next_command();
        Ok(())
    }

    /// Makes `column` the definition of `table`'s column `i` (0-based). The
    /// rows are left alone: a type that is stored in another way is to be
    /// followed by [`Catalog::rewrite`].
    pub fn change_column(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        i: usize,
        column: &Column,
    ) -> Result<()> {
        for (tid, row) in self.rows_of(txn, SYS_ATTRIBUTE_RELID_ATTNUM_INDEX, table.oid)? {
            if int(&row, 1)? == i as i64 + 1 {
                let new = attribute_row(table.oid, i + 1, column);
                self.replace_row(txn, SYS_ATTRIBUTE, tid, &new, &table.name)?;
                txn.next_command();
                return self.ensure_toast(txn, table.oid);
            }
        }
        Err(CatalogError::Corrupt("column without sys_attribute row"))
    }

    /// Adds `column` after the last one of `table`. The rows are left alone:
    /// in those shorter than the definition the column reads as NULL.
    pub fn add_column(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        column: &Column,
    ) -> Result<()> {
        let n = table.columns.len() + 1;
        if n > MAX_ATTRS {
            return Err(TupleError::TooManyAttributes.into());
        }
        let row = attribute_row(table.oid, n, column);
        self.insert_row_checked(txn, SYS_ATTRIBUTE, &row, &table.name)?;
        self.change_class(txn, table.oid, &table.name, |row| {
            row[4] = Value::Int4(n as i32);
        })?;
        txn.next_command();
        self.ensure_toast(txn, table.oid)
    }

    /// Writes the rows of a table to a new file, changed by `f`, and builds
    /// its indexes anew. `old` is the table as its rows are now; the
    /// catalogs have its new definition already. As after PostgreSQL's
    /// rewrites, a snapshot older than this transaction sees no rows. Rows
    /// that have become duplicates are [`CatalogError::DuplicateRows`].
    pub fn rewrite<E: From<CatalogError>>(
        &self,
        txn: &mut Transaction,
        old: &RelationInfo,
        f: &mut dyn FnMut(Vec<Value>) -> std::result::Result<Vec<Value>, E>,
    ) -> std::result::Result<(), E> {
        self.truncate_table(txn, old)?;
        let new = self
            .lookup_oid(txn, old.oid)?
            .ok_or_else(|| CatalogError::UndefinedRelation(old.name.clone()))?;
        let desc = new.desc();
        let heap = HeapFile::open(new.rel, self.pool.clone()).map_err(CatalogError::from)?;
        let indexes = self.table_indexes(txn, &new)?;
        let toast = self.open_toast(&new);
        let pinned = |i| indexes.iter().any(|(x, _)| x.reads(i));
        self.for_each_live::<E>(txn, old, &mut |txn, row| {
            let row = f(row)?;
            let mut write = || -> Result<()> {
                let xid = txn.write_xid()?;
                let short = toast.shrink(txn, &desc, &row, pinned)?;
                let stored = short.as_ref().map_or(&row, |s| &s.row);
                let t = form_tuple(&desc, stored, xid, txn.command_id())?;
                let tid = heap.insert_for(&t, txn)?;
                txn.count_insert(new.oid);
                for (idx, tree) in &indexes {
                    self.insert_entry(txn, &new, idx, tree, &heap, &row, tid)?;
                }
                Ok(())
            };
            write().map_err(|e| match e {
                CatalogError::UniqueViolation(n) => CatalogError::DuplicateRows(n),
                e => e,
            })?;
            Ok(())
        })?;
        txn.next_command();
        Ok(())
    }

    /// Makes `text` the expression of `table`'s CHECK constraint `oid`.
    pub fn change_check(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        oid: u32,
        text: &str,
    ) -> Result<()> {
        for (tid, mut row) in self.rows_of(txn, SYS_CONSTRAINT_CONRELID_INDEX, table.oid)? {
            if int(&row, 0)? == i64::from(oid) {
                row[6] = Value::Text(text.to_owned());
                self.replace_row(txn, SYS_CONSTRAINT, tid, &row, &table.name)?;
                txn.next_command();
            }
        }
        Ok(())
    }

    /// Drops constraint `c` and the index that enforces it, if any.
    pub fn drop_constraint(&self, txn: &mut Transaction, c: &ConstraintInfo) -> Result<()> {
        for (tid, row) in self.rows_of(txn, SYS_CONSTRAINT_CONRELID_INDEX, c.table)? {
            if int(&row, 0)? == i64::from(c.oid) {
                self.delete_row(txn, SYS_CONSTRAINT, tid)?;
            }
        }
        // A foreign key names the index of the table it references.
        if c.foreign.is_none()
            && let Some(oid) = c.index
        {
            for i in self.indexes_of(txn, c.table)? {
                if i.oid == oid {
                    self.drop_plain_index(txn, &i)?;
                }
            }
        }
        txn.next_command();
        Ok(())
    }

    /// Drops an index no constraint needs (any more).
    pub fn drop_plain_index(&self, txn: &mut Transaction, i: &IndexInfo) -> Result<()> {
        self.drop_index_rows(txn, i.oid)?;
        txn.drop_on_commit(i.rel);
        txn.next_command();
        Ok(())
    }

    /// Takes column `i` (0-based) out of `table`'s definition, to be
    /// followed by [`Catalog::rewrite`]. No index or constraint may name it
    /// any more; the column numbers in the others move down.
    pub fn drop_column(&self, txn: &mut Transaction, table: &RelationInfo, i: usize) -> Result<()> {
        let gone = i as u16 + 1;
        let moved = |columns: &Value| -> Result<Value> {
            let Value::Text(t) = columns else {
                return Err(CatalogError::Corrupt("column list is not text"));
            };
            let mut columns = parse_indkey(t)?;
            for c in &mut columns {
                if *c == gone {
                    return Err(CatalogError::Corrupt("dropped column still in use"));
                }
                if *c > gone {
                    *c -= 1;
                }
            }
            Ok(Value::Text(format_indkey(&columns)))
        };
        for (tid, mut row) in self.rows_of(txn, SYS_ATTRIBUTE_RELID_ATTNUM_INDEX, table.oid)? {
            // In column order: the number a row takes has just been freed.
            let n = int(&row, 1)?;
            if n == i64::from(gone) {
                self.delete_row(txn, SYS_ATTRIBUTE, tid)?;
            } else if n > i64::from(gone) {
                row[1] = Value::Int4(n as i32 - 1);
                self.replace_row(txn, SYS_ATTRIBUTE, tid, &row, &table.name)?;
            }
        }
        for (tid, mut row) in self.rows_of(txn, SYS_INDEX_INDRELID_INDEX, table.oid)? {
            row[2] = moved(&row[2])?;
            self.replace_row(txn, SYS_INDEX, tid, &row, &table.name)?;
        }
        let mut tables = vec![table.oid];
        for c in self.referencing(txn, table.oid)? {
            if !tables.contains(&c.table) {
                tables.push(c.table);
            }
        }
        for t in tables {
            for (tid, mut row) in self.rows_of(txn, SYS_CONSTRAINT_CONRELID_INDEX, t)? {
                let mut new = row.clone();
                if t == table.oid {
                    new[5] = moved(&row[5])?;
                }
                if int(&row, 7)? == i64::from(table.oid) {
                    new[8] = moved(&row[8])?;
                }
                if new != row {
                    row = new;
                    self.replace_row(txn, SYS_CONSTRAINT, tid, &row, &table.name)?;
                }
            }
        }
        for s in self.owned_sequences(txn, table.oid)? {
            match s.def.owned_by {
                Some((_, c)) if c == gone => self.drop_owned_sequence(txn, &s)?,
                Some((t, c)) if c > gone => self.own_sequence(txn, &s, t, c - 1)?,
                _ => {}
            }
        }
        self.change_class(txn, table.oid, &table.name, |row| {
            row[4] = Value::Int4(table.columns.len() as i32 - 1);
        })?;
        txn.next_command();
        Ok(())
    }
}
