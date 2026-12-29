//! Partial indexes: an index with a condition has entries only for the rows
//! that satisfy it. The condition is stored as SQL text; expressions belong
//! to the SQL layer, which gives the catalog a function that makes a test of
//! rows from the text.

use std::any::Any;
use std::fmt;

use super::*;

/// The condition of a partial index, bound.
pub trait RowTest: fmt::Debug + Send + Sync {
    /// Whether the index has an entry for `row`.
    fn holds(&self, row: &[Value]) -> Result<bool>;
    /// For the SQL layer, which made it.
    fn as_any(&self) -> &dyn Any;
}

/// Binds the text of a condition over the rows of a table.
pub type PredicateBinder =
    fn(&Catalog, &mut Transaction, &RelationInfo, &str) -> Result<Arc<dyn RowTest>>;

/// The condition of a partial index.
#[derive(Debug)]
pub struct IndexPredicate {
    /// As SQL text.
    pub text: String,
    /// Bound at first use, and shared through the catalog cache, which is
    /// reloaded after any change of the table.
    test: OnceLock<Arc<dyn RowTest>>,
}

impl PartialEq for IndexPredicate {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Eq for IndexPredicate {}

impl IndexPredicate {
    pub(super) fn new(text: String) -> Self {
        Self {
            text,
            test: OnceLock::new(),
        }
    }

    /// The bound condition (see [`Catalog::bound_indexes`]).
    pub fn test(&self) -> Result<&dyn RowTest> {
        match self.test.get() {
            Some(t) => Ok(t.as_ref()),
            None => Err(CatalogError::Corrupt("index predicate not bound")),
        }
    }
}

impl IndexInfo {
    /// Whether the index has an entry for `row` of its table.
    pub fn covers(&self, row: &[Value]) -> Result<bool> {
        match &self.predicate {
            None => Ok(true),
            Some(p) => p.test()?.holds(row),
        }
    }
}

impl Catalog {
    /// Sets how the conditions of partial indexes are bound. Only the first
    /// call has an effect.
    pub fn set_predicate_binder(&self, f: PredicateBinder) {
        let _ = self.predicates.set(f);
    }

    /// The indexes of `table`, with their conditions bound.
    pub fn bound_indexes(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
    ) -> Result<Vec<IndexInfo>> {
        let indexes = self.indexes_of(txn, table.oid)?;
        self.bind_predicates(txn, table, &indexes)?;
        Ok(indexes)
    }

    pub(super) fn bind_predicates(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        indexes: &[IndexInfo],
    ) -> Result<()> {
        for p in indexes.iter().filter_map(|i| i.predicate.as_ref()) {
            if p.test.get().is_none() {
                let bind = self
                    .predicates
                    .get()
                    .ok_or(CatalogError::Corrupt("no binder for index predicates"))?;
                let _ = p.test.set(bind(self, txn, table, &p.text)?);
            }
        }
        Ok(())
    }

    /// Makes `text` the condition of the index `oid` of `table`.
    pub fn change_predicate(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        oid: u32,
        text: &str,
    ) -> Result<()> {
        for (tid, mut row) in self.rows_of(txn, SYS_INDEX_INDRELID_INDEX, table.oid)? {
            if int(&row, 0)? == i64::from(oid) {
                row[6] = Value::Text(text.to_owned());
                self.replace_row(txn, SYS_INDEX, tid, &row, &table.name)?;
                txn.next_command();
            }
        }
        Ok(())
    }
}
