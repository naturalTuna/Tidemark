//! Table privileges (GRANT/REVOKE, DESIGN r42).
//!
//! One sys_privilege row per (table, grantee), as Oracle's OBJAUTH$ keeps
//! grants in rows of their own (PostgreSQL stores an ACL array in the
//! pg_class row). A table's owner holds every privilege without a row, and
//! superusers pass every check.

use super::{CatalogError, Result};

/// The grantee of a privilege given to everyone (PostgreSQL's
/// ACL_ID_PUBLIC). No role has this oid.
pub const PUBLIC_OID: u32 = 0;

/// A set of table privileges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Privileges(u8);

/// Each privilege with its letter in sys_privilege (PostgreSQL's ACL
/// letters) and its SQL name.
const ALL: [(Privileges, char, &str); 7] = [
    (Privileges::SELECT, 'r', "SELECT"),
    (Privileges::INSERT, 'a', "INSERT"),
    (Privileges::UPDATE, 'w', "UPDATE"),
    (Privileges::DELETE, 'd', "DELETE"),
    (Privileges::TRUNCATE, 'D', "TRUNCATE"),
    (Privileges::REFERENCES, 'x', "REFERENCES"),
    (Privileges::USAGE, 'U', "USAGE"),
];

impl Privileges {
    pub const NONE: Self = Self(0);
    pub const SELECT: Self = Self(1);
    pub const INSERT: Self = Self(1 << 1);
    pub const UPDATE: Self = Self(1 << 2);
    pub const DELETE: Self = Self(1 << 3);
    pub const REFERENCES: Self = Self(1 << 4);
    /// Sequences only.
    pub const USAGE: Self = Self(1 << 5);
    pub const TRUNCATE: Self = Self(1 << 6);
    /// What a table has.
    pub const ALL: Self = Self(0b101_1111);
    /// What a sequence has.
    pub const SEQUENCE: Self = Self(1 | 1 << 2 | 1 << 5);

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The privileges of `self` that are not in `other`.
    #[must_use]
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub fn contains(self, other: Self) -> bool {
        other.without(self).is_empty()
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// SQL names of the privileges in the set.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        ALL.into_iter()
            .filter(move |(p, _, _)| self.contains(*p))
            .map(|(_, _, name)| name)
    }

    /// The form stored in sys_privilege.
    pub(super) fn letters(self) -> String {
        ALL.into_iter()
            .filter(|(p, _, _)| self.contains(*p))
            .map(|(_, c, _)| c)
            .collect()
    }

    pub(super) fn from_letters(s: &str) -> Result<Self> {
        s.chars().try_fold(Self::NONE, |set, c| {
            ALL.into_iter()
                .find(|(_, l, _)| *l == c)
                .map(|(p, _, _)| set.union(p))
                .ok_or(CatalogError::Corrupt("unknown privilege letter"))
        })
    }
}

/// What one grantee was granted on one table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grant {
    pub table: u32,
    /// A role's oid, or [`PUBLIC_OID`].
    pub grantee: u32,
    pub privileges: Privileges,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_roundtrip() {
        let p = Privileges::SELECT.union(Privileges::DELETE);
        assert_eq!(p.letters(), "rd");
        assert_eq!(Privileges::from_letters("rd").unwrap(), p);
        assert_eq!(Privileges::from_letters("rawdDx").unwrap(), Privileges::ALL);
        assert!(Privileges::from_letters("q").is_err());
    }

    #[test]
    fn set_operations() {
        let p = Privileges::ALL.without(Privileges::UPDATE);
        assert!(p.contains(Privileges::SELECT) && !p.contains(Privileges::UPDATE));
        assert!(!p.contains(Privileges::SELECT.union(Privileges::UPDATE)));
        assert_eq!(
            p.names().collect::<Vec<_>>(),
            ["SELECT", "INSERT", "DELETE", "TRUNCATE", "REFERENCES"]
        );
    }
}
