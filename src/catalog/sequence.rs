//! Sequences: a sys_class row of kind `S`, a sys_sequence row with how it
//! counts, and a relation file with its current value
//! (`access::sequence`).
//!
//! Creating, dropping and restarting one is transactional like other DDL;
//! only the value in the file changes outside transactions.

use super::*;
use crate::access::sequence::{self, State, Steps};

/// A sequence as described by sys_class and sys_sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceInfo {
    pub oid: u32,
    pub name: String,
    pub rel: RelFileId,
    /// The owning role's oid.
    pub owner: u32,
    pub def: SequenceDef,
}

/// How a sequence is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceDef {
    pub ty: SequenceType,
    pub start: i64,
    pub steps: Steps,
    /// As declared; every session takes one value at a time.
    pub cache: i64,
    /// The table and column (1-based) the sequence goes away with.
    pub owned_by: Option<(u32, u16)>,
}

/// The integer type whose range bounds a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceType {
    SmallInt,
    Integer,
    BigInt,
}

impl SequenceType {
    pub fn range(self) -> (i64, i64) {
        match self {
            Self::SmallInt => (i64::from(i16::MIN), i64::from(i16::MAX)),
            Self::Integer => (i64::from(i32::MIN), i64::from(i32::MAX)),
            Self::BigInt => (i64::MIN, i64::MAX),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::SmallInt => "smallint",
            Self::Integer => "integer",
            Self::BigInt => "bigint",
        }
    }

    /// PostgreSQL's type OID.
    fn oid(self) -> i32 {
        match self {
            Self::SmallInt => 21,
            Self::Integer => 23,
            Self::BigInt => 20,
        }
    }

    fn from_oid(oid: i64) -> Result<Self> {
        Ok(match oid {
            21 => Self::SmallInt,
            23 => Self::Integer,
            20 => Self::BigInt,
            _ => return Err(CatalogError::Corrupt("unknown sequence type")),
        })
    }
}

fn sequence_row(oid: u32, d: &SequenceDef) -> Vec<Value> {
    let (table, column) = d.owned_by.unwrap_or((0, 0));
    vec![
        Value::Int8(i64::from(oid)),
        Value::Int4(d.ty.oid()),
        Value::Int8(d.start),
        Value::Int8(d.steps.increment),
        Value::Int8(d.steps.min),
        Value::Int8(d.steps.max),
        Value::Int8(d.cache),
        Value::Bool(d.steps.cycle),
        Value::Int8(i64::from(table)),
        Value::Int4(i32::from(column)),
    ]
}

fn def_from_row(r: &[Value]) -> Result<SequenceDef> {
    let table = int(r, 8)? as u32;
    Ok(SequenceDef {
        ty: SequenceType::from_oid(int(r, 1)?)?,
        start: int(r, 2)?,
        steps: Steps {
            increment: int(r, 3)?,
            min: int(r, 4)?,
            max: int(r, 5)?,
            cycle: boolean(r, 7)?,
        },
        cache: int(r, 6)?,
        owned_by: (table != 0).then_some((table, int(r, 9)? as u16)),
    })
}

impl Catalog {
    /// Creates sequence `name`, owned by role `owner`.
    pub fn create_sequence(
        &self,
        txn: &mut Transaction,
        name: &str,
        def: &SequenceDef,
        owner: u32,
    ) -> Result<SequenceInfo> {
        self.lock_user(txn, owner, LockMode::AccessShare)?;
        txn.write_xid()?;
        let oid = self.engine()?.allocate_oid()?;
        let rel = RelFileId(oid);
        let class = class_row(oid, name, RELKIND_SEQUENCE, rel, 0, owner);
        self.insert_row_checked(txn, SYS_CLASS, &class, name)?;
        self.insert_row_checked(txn, SYS_SEQUENCE, &sequence_row(oid, def), name)?;
        self.engine()?.create_relation(rel)?;
        txn.drop_on_abort(rel);
        sequence::create(&self.pool, rel, State::at(def.start, false))?;
        txn.lock_relation(rel, LockMode::AccessExclusive)?;
        txn.next_command();
        Ok(SequenceInfo {
            oid,
            name: name.to_owned(),
            rel,
            owner,
            def: def.clone(),
        })
    }

    /// The definition of the sequence `r`.
    pub fn sequence(&self, txn: &mut Transaction, r: &RelationInfo) -> Result<SequenceInfo> {
        let def = match self.cached(txn, Key::Sequence(r.oid), |v| {
            Ok(Entry::Sequence(self.load_sequence(v, r.oid)?))
        })? {
            Entry::Sequence(d) => d,
            _ => return Err(CatalogError::Corrupt("catalog cache entry of another kind")),
        };
        Ok(SequenceInfo {
            oid: r.oid,
            name: r.name.clone(),
            rel: r.rel,
            owner: r.owner,
            def,
        })
    }

    fn load_sequence(&self, v: &View, oid: u32) -> Result<SequenceDef> {
        let rows = self.lookup_in(
            v,
            SYS_SEQUENCE_SEQRELID_INDEX,
            &[DataType::Int8],
            &[Value::Int8(i64::from(oid))],
        )?;
        match rows.as_slice() {
            [(_, row)] => def_from_row(row),
            _ => Err(CatalogError::Corrupt("sequence without sys_sequence row")),
        }
    }

    /// All sequences, by name.
    pub fn sequences(&self, txn: &mut Transaction) -> Result<Vec<SequenceInfo>> {
        let mut out = Vec::new();
        for r in self.sequence_relations(txn)? {
            out.push(self.sequence(txn, &r)?);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The sys_class entries of all sequences.
    pub fn sequence_relations(&self, txn: &mut Transaction) -> Result<Vec<RelationInfo>> {
        let v = View::of(txn);
        self.relations_of_kind(txn, &v, RELKIND_SEQUENCE)
    }

    /// The sequences that go away with a column of `table`.
    pub fn owned_sequences(&self, txn: &mut Transaction, table: u32) -> Result<Vec<SequenceInfo>> {
        let v = self.latest(txn);
        let mut out = Vec::new();
        for r in self.sequence.scan_mvcc(v.snap.clone(), v.me, txn.tm())? {
            let row = deform_tuple(&sequence_desc(), &r?.1)?;
            let def = def_from_row(&row)?;
            if def.owned_by.is_some_and(|(t, _)| t == table) {
                let r = self
                    .load_oid(&v, int(&row, 0)? as u32)?
                    .ok_or(CatalogError::Corrupt("sequence without sys_class row"))?;
                out.push(SequenceInfo {
                    oid: r.oid,
                    name: r.name,
                    rel: r.rel,
                    owner: r.owner,
                    def,
                });
            }
        }
        out.sort_by_key(|s| s.oid);
        Ok(out)
    }

    /// Makes `s` go away with column `column` (1-based) of `table`.
    pub fn own_sequence(
        &self,
        txn: &mut Transaction,
        s: &SequenceInfo,
        table: u32,
        column: u16,
    ) -> Result<()> {
        let mut def = s.def.clone();
        def.owned_by = Some((table, column));
        self.redefine_sequence(txn, s, &def)
    }

    /// Changes the definition of `s`, not its state.
    pub fn redefine_sequence(
        &self,
        txn: &mut Transaction,
        s: &SequenceInfo,
        def: &SequenceDef,
    ) -> Result<()> {
        for (tid, _) in self.rows_of(txn, SYS_SEQUENCE_SEQRELID_INDEX, s.oid)? {
            self.replace_row(txn, SYS_SEQUENCE, tid, &sequence_row(s.oid, def), &s.name)?;
        }
        txn.next_command();
        Ok(())
    }

    /// Sets `s` back to its start.
    pub fn restart_sequence(&self, txn: &mut Transaction, s: &SequenceInfo) -> Result<()> {
        self.rewrite_sequence(txn, s, State::at(s.def.start, false))
    }

    /// Gives `s` the state `state`. Unlike setval() this is transactional:
    /// the sequence gets a new file.
    pub fn rewrite_sequence(
        &self,
        txn: &mut Transaction,
        s: &SequenceInfo,
        state: State,
    ) -> Result<()> {
        txn.lock_relation(RelFileId(s.oid), LockMode::AccessExclusive)?;
        txn.write_xid()?;
        let rel = RelFileId(self.engine()?.allocate_oid()?);
        self.change_class(txn, s.oid, &s.name, |row| {
            row[3] = Value::Int8(i64::from(rel.0));
        })?;
        self.engine()?.create_relation(rel)?;
        txn.drop_on_abort(rel);
        sequence::create(&self.pool, rel, state)?;
        txn.drop_on_commit(s.rel);
        txn.next_command();
        Ok(())
    }

    /// Drops a sequence with what owns it.
    pub(super) fn drop_owned_sequence(
        &self,
        txn: &mut Transaction,
        s: &SequenceInfo,
    ) -> Result<()> {
        txn.lock_relation(RelFileId(s.oid), LockMode::AccessExclusive)?;
        self.drop_sequence(txn, s)
    }

    /// Drops the sequence `s`, which the caller has locked AccessExclusive.
    pub fn drop_sequence(&self, txn: &mut Transaction, s: &SequenceInfo) -> Result<()> {
        for (tid, _) in self.rows_of(txn, SYS_SEQUENCE_SEQRELID_INDEX, s.oid)? {
            self.delete_row(txn, SYS_SEQUENCE, tid)?;
        }
        for (tid, _) in self.rows_of(txn, SYS_CLASS_OID_INDEX, s.oid)? {
            self.delete_row(txn, SYS_CLASS, tid)?;
        }
        for (tid, _) in self.grant_rows(&self.latest(txn), s.oid)? {
            self.delete_row(txn, SYS_PRIVILEGE, tid)?;
        }
        txn.drop_on_commit(s.rel);
        txn.next_command();
        Ok(())
    }
}
