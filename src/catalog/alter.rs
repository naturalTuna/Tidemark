//! Catalog changes of ALTER TABLE. The caller holds AccessExclusive on the
//! table and has checked [`Catalog::snapshot_is_current`].

use super::schema::*;
use super::{Catalog, CatalogError, Column, RelationInfo, Result, View, attribute_row, int};
use crate::access::heap::HeapFile;
use crate::access::tuple::{Tid, deform_tuple};
use crate::storage::backend::RelFileId;
use crate::txn::Transaction;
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
        let rows = heap
            .scan_mvcc(v.snap, v.me, self.tm.as_ref())
            .map_err(CatalogError::from)?;
        for (n, r) in rows.enumerate() {
            if n % 1024 == 0 {
                txn.check_interrupt().map_err(CatalogError::from)?;
            }
            let row = deform_tuple(&desc, &r.map_err(CatalogError::from)?.1)
                .map_err(CatalogError::from)?;
            f(txn, row)?;
        }
        Ok(())
    }

    /// Puts `row` in the place of the catalog row at `tid`.
    fn replace_row(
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
    fn rows_of(
        &self,
        txn: &mut Transaction,
        idx: RelFileId,
        oid: u32,
    ) -> Result<Vec<(Tid, Vec<Value>)>> {
        let v = self.latest(txn);
        self.lookup_in(&v, idx, &[DataType::Int8], &[Value::Int8(i64::from(oid))])
    }

    /// Changes the sys_class row of relation `oid`.
    fn change_class(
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

    /// Makes `column` the definition of `table`'s column `i` (0-based). Its
    /// type may not change: the rows are left alone.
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
                return Ok(());
            }
        }
        Err(CatalogError::Corrupt("column without sys_attribute row"))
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
}
