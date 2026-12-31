//! The chunk tables of tables with columns of variable length
//! (`access::toast`): made with the table, emptied and dropped with it.
//!
//! A chunk table is found by its name, `sys_toast_<oid of the table>`, so
//! data directories from before there were any need no change; there VACUUM
//! makes the missing ones. It has no sys_attribute rows: its columns are
//! always the same.

use super::*;
use crate::access::toast::{self, Toast, ToastInfo};

fn toast_name(table: u32) -> String {
    format!("sys_toast_{table}")
}

fn varies(columns: &[Column]) -> bool {
    columns.iter().any(|c| c.ty.fixed_len().is_none())
}

pub(super) fn toast_columns() -> Vec<Column> {
    (toast::COLUMNS.iter())
        .map(|(name, ty)| Column {
            not_null: true,
            ..Column::new(name, *ty)
        })
        .collect()
}

impl RelationInfo {
    /// Whether it is a user's table that may get values too large for a row
    /// and has no chunk table for them.
    pub fn lacks_toast(&self) -> bool {
        self.kind == RelKind::Table
            && self.toast.is_none()
            && self.oid >= crate::wal::recovery::FIRST_OID
            && varies(&self.columns)
    }
}

impl IndexInfo {
    /// Whether column `i` (0-based) decides about a row's entry.
    pub fn reads(&self, i: usize) -> bool {
        self.predicate.is_some() || self.columns.iter().any(|&c| usize::from(c) == i + 1)
    }
}

impl Catalog {
    /// Makes the chunk table of `table`, which nobody else is changing the
    /// definition of. `None` if some relation has taken its name.
    pub fn create_toast(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
    ) -> Result<Option<ToastInfo>> {
        let name = toast_name(table.oid);
        let v = self.latest(txn);
        if !self.class_rows_named(&v, &name)?.is_empty() {
            return Ok(None);
        }
        txn.write_xid()?;
        let oid = self.engine()?.allocate_oid()?;
        let rel = RelFileId(oid);
        let columns = toast_columns();
        let row = class_row(oid, &name, RELKIND_TOAST, rel, columns.len(), 0);
        self.insert_row_checked(txn, SYS_CLASS, &row, &name)?;
        self.engine()?.create_relation(rel)?;
        txn.drop_on_abort(rel);
        let info = RelationInfo {
            oid,
            name: name.clone(),
            kind: RelKind::Toast,
            rel,
            columns,
            owner: 0,
            view: None,
            toast: None,
        };
        let def = IndexDef::plain(vec![1, 2, 3], true);
        let index = self.build_index(txn, &format!("{name}_index"), &info, def, false)?;
        txn.next_command();
        Ok(Some(ToastInfo {
            oid,
            rel,
            index_oid: index.oid,
            index: index.rel,
        }))
    }

    fn class_rows_named(&self, v: &View, name: &str) -> Result<Vec<(Tid, Vec<Value>)>> {
        self.lookup_in(
            v,
            SYS_CLASS_RELNAME_INDEX,
            &[DataType::Text],
            &[Value::Text(name.to_owned())],
        )
    }

    /// The chunk table of `table`, as `v` sees the catalogs.
    pub(super) fn load_toast(
        &self,
        v: &View,
        table: u32,
        columns: &[Column],
    ) -> Result<Option<ToastInfo>> {
        if table < crate::wal::recovery::FIRST_OID || !varies(columns) {
            return Ok(None);
        }
        let rows = self.class_rows_named(v, &toast_name(table))?;
        let Some((_, row)) = rows.first() else {
            return Ok(None);
        };
        // A table of a user by that name.
        if text(row, 2)? != RELKIND_TOAST {
            return Ok(None);
        }
        let oid = int(row, 0)? as u32;
        let indexes = self.load_indexes(v, oid)?;
        let [index] = indexes.as_slice() else {
            return Err(CatalogError::Corrupt("chunk table without its index"));
        };
        Ok(Some(ToastInfo {
            oid,
            rel: RelFileId(int(row, 3)? as u32),
            index_oid: index.oid,
            index: index.rel,
        }))
    }

    /// Drops the chunk table of `table`, which the caller is dropping.
    pub(super) fn drop_toast(&self, txn: &mut Transaction, table: &RelationInfo) -> Result<()> {
        let Some(t) = &table.toast else {
            return Ok(());
        };
        // Autovacuum may be at it.
        txn.lock_relation(RelFileId(t.oid), LockMode::AccessExclusive)?;
        self.drop_index_rows(txn, t.index_oid)?;
        txn.drop_on_commit(t.index);
        for (tid, _) in self.rows_of(txn, SYS_CLASS_OID_INDEX, t.oid)? {
            self.delete_row(txn, SYS_CLASS, tid)?;
        }
        txn.drop_on_commit(t.rel);
        Ok(())
    }

    /// The large values of `table`.
    pub fn open_toast(&self, table: &RelationInfo) -> Toast {
        Toast::new(table.toast, &self.pool)
    }

    /// The row in `tuple` with the columns read that `index` looks at. Only
    /// a value moved out before the column had an index takes more than the
    /// tuple.
    pub(super) fn row_for_index(
        &self,
        table: &RelationInfo,
        desc: &TupleDesc,
        index: &IndexInfo,
        tuple: &[u8],
    ) -> Result<Vec<Value>> {
        let mut row = deform_tuple(desc, tuple)?;
        self.open_toast(table)
            .read_columns(desc, &mut row, |i| index.reads(i))?;
        Ok(row)
    }
}
