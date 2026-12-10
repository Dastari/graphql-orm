//! Entity-reference GraphQL input, submission notice, and handle-block types.

use async_graphql::{Enum, InputObject, SimpleObject};

use crate::ModelInputBlock;

/// One structured reference a sender attached to a message.
///
/// The value proves nothing. It names a host entity the sender would like the
/// model to see; the host decides, for the principal current at each use,
/// whether any data is produced.
#[derive(Clone, Debug, InputObject, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiEntityReferenceInput {
    /// Host-registered reference kind.
    pub kind: String,
    /// Host-defined opaque identifier within that kind.
    pub id: String,
}

/// Why a reference produced no data when its message was submitted.
///
/// A notice describes that one moment. The reference is stored either way and
/// is resolved again at every later use.
#[derive(Clone, Copy, Debug, Enum, PartialEq, Eq)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiEntityReferenceNoticeCode {
    /// The host produced no data. This one code covers an entity that does
    /// not exist, one the sender may not read, and a resolver failure, so it
    /// never reveals whether the entity exists.
    Unavailable,
    /// The sender may read the entity, but its resolved data exceeded the
    /// configured byte limit and was dropped.
    TooLarge,
}

/// Typed notice for one reference that produced no data at submission.
#[derive(Clone, Debug, SimpleObject, PartialEq, Eq)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiEntityReferenceNotice {
    /// Zero-based position of the reference in the submitted list.
    pub reference_index: i32,
    /// Submitted kind.
    pub kind: String,
    /// Submitted identifier.
    pub id: String,
    /// Why no data was produced.
    pub code: AiEntityReferenceNoticeCode,
}

/// Model input for the entity references of one message.
///
/// The blocks are handles. They carry no data and are safe to clone, store
/// and log; the provider-call executor resolves them at dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct AiMessageEntityReferenceInput {
    /// Message that carries the references.
    pub message_id: uuid::Uuid,
    /// One handle block per stored reference, in submission order.
    pub blocks: Vec<ModelInputBlock>,
}
