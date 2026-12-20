//! SQLite write authority, hook request binding, post-image, repository-only, and transient input contracts.

mod composite_key_mutations;
mod create_acknowledge;
#[cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
#[path = "../support/create_receipt.rs"]
mod create_receipt;
mod hook_request_authority;
mod repository_only_entity;
mod row_write_post_image;
mod transient_input_and_delete_version;
mod write_authority_binding;
