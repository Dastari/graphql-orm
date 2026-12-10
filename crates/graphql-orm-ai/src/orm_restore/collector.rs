//! Bounded ORM snapshot collector for restore fact collection.

mod attachments;
mod collect;
mod core_rows;
mod policies;
mod types;

pub use types::OrmAiRestoreFactCollector;
