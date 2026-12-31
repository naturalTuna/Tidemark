//! Views: a sys_class row of kind `v` without a file, the columns in
//! sys_attribute, and a sys_view row with the query as SQL text and the
//! relations it names (PostgreSQL has the parsed query in pg_rewrite and
//! the relations in pg_depend).

use super::*;

/// What a view stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewDef {
    /// The query, `*` written out as the columns it meant.
    pub query: String,
    /// The oids of the relations the query names.
    pub uses: Vec<u32>,
}

fn view_row(oid: u32, d: &ViewDef) -> Vec<Value> {
    let uses: Vec<String> = d.uses.iter().map(u32::to_string).collect();
    vec![
        Value::Int8(i64::from(oid)),
        Value::Text(d.query.clone()),
        Value::Text(uses.join(" ")),
    ]
}

impl Catalog {
    /// The definition of view `oid` as `v` sees it.
    pub(super) fn load_view(&self, v: &View, oid: u32) -> Result<ViewDef> {
        let rows = self.lookup_in(
            v,
            SYS_VIEW_VIEWRELID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(oid))],
        )?;
        let [(_, r)] = rows.as_slice() else {
            return Err(CatalogError::Corrupt("view without one sys_view row"));
        };
        Ok(ViewDef {
            query: text(r, 1)?,
            uses: text(r, 2)?
                .split_whitespace()
                .map(|o| o.parse().map_err(|_| CatalogError::Corrupt("bad viewuses")))
                .collect::<Result<_>>()?,
        })
    }

    /// Creates view `name`, owned by role `owner`. The caller has the
    /// relations it uses locked.
    pub fn create_view(
        &self,
        txn: &mut Transaction,
        name: &str,
        columns: &[Column],
        def: &ViewDef,
        owner: u32,
    ) -> Result<RelationInfo> {
        self.lock_user(txn, owner, LockMode::AccessShare)?;
        txn.write_xid()?;
        let oid = self.engine()?.allocate_oid()?;
        let class = class_row(oid, name, RELKIND_VIEW, RelFileId(0), columns.len(), owner);
        self.insert_row_checked(txn, SYS_CLASS, &class, name)?;
        self.insert_view_rows(txn, oid, name, columns, def)?;
        txn.lock_relation(RelFileId(oid), LockMode::AccessExclusive)?;
        txn.next_command();
        Ok(RelationInfo {
            oid,
            name: name.to_owned(),
            kind: RelKind::View,
            toast: None,
            rel: RelFileId(0),
            columns: columns.to_vec(),
            owner,
            view: Some(Arc::new(def.clone())),
        })
    }

    fn insert_view_rows(
        &self,
        txn: &mut Transaction,
        oid: u32,
        name: &str,
        columns: &[Column],
        def: &ViewDef,
    ) -> Result<()> {
        for (i, c) in columns.iter().enumerate() {
            self.insert_row_checked(txn, SYS_ATTRIBUTE, &attribute_row(oid, i + 1, c), name)?;
        }
        self.insert_row_checked(txn, SYS_VIEW, &view_row(oid, def), name)?;
        Ok(())
    }

    fn delete_view_rows(&self, txn: &mut Transaction, oid: u32) -> Result<()> {
        for (idx, table) in [
            (SYS_ATTRIBUTE_RELID_ATTNUM_INDEX, SYS_ATTRIBUTE),
            (SYS_VIEW_VIEWRELID_INDEX, SYS_VIEW),
        ] {
            for (tid, _) in self.rows_of(txn, idx, oid)? {
                self.delete_row(txn, table, tid)?;
            }
        }
        Ok(())
    }

    /// Gives the view `r`, which the caller has locked AccessExclusive,
    /// another definition.
    pub fn replace_view(
        &self,
        txn: &mut Transaction,
        r: &RelationInfo,
        columns: &[Column],
        def: &ViewDef,
    ) -> Result<()> {
        self.delete_view_rows(txn, r.oid)?;
        self.insert_view_rows(txn, r.oid, &r.name, columns, def)?;
        self.change_class(txn, r.oid, &r.name, |row| {
            row[4] = Value::Int4(columns.len() as i32);
        })?;
        txn.next_command();
        Ok(())
    }

    /// Drops the view `r`, which the caller has locked AccessExclusive.
    pub fn drop_view(&self, txn: &mut Transaction, r: &RelationInfo) -> Result<()> {
        self.delete_view_rows(txn, r.oid)?;
        for (tid, _) in self.rows_of(txn, SYS_CLASS_OID_INDEX, r.oid)? {
            self.delete_row(txn, SYS_CLASS, tid)?;
        }
        for (tid, _) in self.grant_rows(&self.latest(txn), r.oid)? {
            self.delete_row(txn, SYS_PRIVILEGE, tid)?;
        }
        txn.next_command();
        Ok(())
    }

    /// All views, as `txn` sees them.
    pub fn views(&self, txn: &mut Transaction) -> Result<Vec<RelationInfo>> {
        let v = View::of(txn);
        self.relations_of_kind(txn, &v, RELKIND_VIEW)
    }

    /// The views whose query names relation `oid`, committed since the
    /// transaction's snapshot or not. No more can come while the caller
    /// holds an exclusive lock on it.
    pub fn views_using(&self, txn: &mut Transaction, oid: u32) -> Result<Vec<RelationInfo>> {
        let v = self.latest(txn);
        let mut views = self.relations_of_kind(txn, &v, RELKIND_VIEW)?;
        views.retain(|r| r.view.as_ref().is_some_and(|d| d.uses.contains(&oid)));
        Ok(views)
    }
}
