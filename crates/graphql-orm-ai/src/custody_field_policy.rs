//! Field-policy custody for the crate's own persistence.
//!
//! Generated repository reads and writes ask the host's `FieldPolicy` about
//! every field, with the field's policy key or `None`, and they pass no
//! access context. The records this crate persists are custody records it
//! owns: a host policy that denies fields it does not know, or every
//! repository write without an access context, must not stop the crate from
//! reading or writing its own rows. Every internal database handle therefore
//! carries the host policy behind `CustodyFieldPolicy`, which answers
//! repository-surface field decisions for this crate's entities itself and
//! delegates everything else unchanged.
//!
//! The wrapped handle never leaves the crate: public `database()` accessors
//! return the handle the host supplied.

mod policy;
#[cfg(all(test, feature = "sqlite"))]
pub(crate) mod tests;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub(crate) use policy::custody_database;
