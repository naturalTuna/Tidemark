//! SQL layer: parsing (sqlparser, PostgreSQL dialect), binding, planning,
//! and Volcano-style execution (DESIGN r11).

pub mod datum;
pub mod error;
pub mod expr;

pub use error::{Result, SqlError};
pub mod access;
pub mod activity;
pub mod alter;
pub mod arrays;
pub mod autovacuum;
pub mod binder;
pub mod calls;
pub mod copy;
pub mod cursor;
pub mod exec;
pub mod explain;
pub mod funcs;
mod hash;
pub mod infoschema;
mod json;
mod keys;
mod lock_rows;
pub mod params;
pub mod pgcatalog;
pub mod plan;
pub mod planner;
pub mod regex;
pub mod ri;
pub mod sequence;
pub mod session;
pub mod settings;
pub mod spill;
pub mod sysviews;
mod to_char;
pub mod view;
mod window;
pub mod writer;

#[cfg(test)]
mod access_tests;
#[cfg(test)]
mod alter_tests;
#[cfg(test)]
mod array_tests;
#[cfg(test)]
mod calls_tests;
#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod explain_tests;
#[cfg(test)]
mod func_tests;
#[cfg(test)]
mod gin_tests;
#[cfg(test)]
mod hot_tests;
#[cfg(test)]
mod index_tests;
#[cfg(test)]
mod join_tests;
#[cfg(test)]
mod json_tests;
#[cfg(test)]
mod lock_tests;
#[cfg(test)]
mod order_tests;
#[cfg(test)]
mod prepared_tests;
#[cfg(test)]
mod savepoint_tests;
#[cfg(test)]
mod sequence_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod spill_tests;
#[cfg(test)]
mod subquery_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod to_char_tests;
#[cfg(test)]
mod toast_tests;
#[cfg(test)]
mod type_tests;
#[cfg(test)]
mod view_tests;
#[cfg(test)]
mod window_tests;
#[cfg(test)]
mod zone_tests;

pub use autovacuum::{Autovacuum, AutovacuumConfig};
pub use session::{CopyOut, Database, DbOptions, QueryResult, Session, SessionDefaults};
