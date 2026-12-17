//! Commit-witnessed relation transitions.
//!
//! A generated update that moves a source row from one relation target to
//! another (or to none) issues a [`RelationTransition`] on its own
//! transaction. Generated `Changed` subscriptions use it to invalidate the
//! former target after commit, and only when
//! [`RowPolicy::can_read_relation_transition`](super::RowPolicy::can_read_relation_transition)
//! explicitly allows that historical fact to be disclosed.

use super::sql_value::SqlValue;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Commit receipt shared by every transition issued on one transaction.
///
/// Only the transaction that issued it can set it, after its `COMMIT`
/// succeeded. A rollback, a refused commit or a failed `COMMIT` leaves it
/// unset forever.
#[derive(Clone)]
pub(crate) struct CommitReceipt(Arc<AtomicBool>);

impl CommitReceipt {
    #[cfg_attr(
        not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
        allow(dead_code)
    )]
    pub(crate) fn pending() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    #[cfg_attr(
        not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
        allow(dead_code)
    )]
    pub(crate) fn seal(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn committed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Supersession flag shared by one queued relation transition and every event
/// queued with it.
///
/// A later write of the same source row's relation in the same transaction
/// sets it, before commit: the earlier, intermediate transition then never
/// counts as committed and its queued events are dropped, so only the
/// transaction's net transition is released.
#[derive(Clone)]
pub(crate) struct Supersession(Arc<AtomicBool>);

impl Supersession {
    #[cfg_attr(
        not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
        allow(dead_code)
    )]
    pub(crate) fn pending() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    #[cfg_attr(
        not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
        allow(dead_code)
    )]
    pub(crate) fn supersede(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn superseded(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// One committed change of a source row's declared relation tuple.
///
/// A generated update issues it on its own transaction when the update moves
/// a source row from a former relation target to another target or to no
/// target. It carries the complete source key, the relation's before-image
/// tuple (the source's mapped values as the transaction found them) and its
/// post-image tuple, the former target's complete key, and the new target's
/// complete key when one exists. It is also a commit receipt:
/// [`Self::is_committed`] is true only once the issuing transaction committed.
///
/// It is opaque. There is no public constructor, `Default` or
/// `Deserialize`, so a host cannot forge one. It proves a past database fact
/// only, never present authority to disclose it: generated subscriptions
/// still require the subscriber to read the current source row and the
/// former target under their row, field, key and operation rules, and ask
/// [`RowPolicy::can_read_relation_transition`](super::RowPolicy::can_read_relation_transition),
/// which denies unless the host overrides it.
pub struct RelationTransition {
    source_entity: &'static str,
    source_policy_key: Option<&'static str>,
    relation: &'static str,
    target_entity: &'static str,
    target_policy_key: Option<&'static str>,
    source_keys: Vec<SqlValue>,
    former_tuple: Vec<SqlValue>,
    new_tuple: Option<Vec<SqlValue>>,
    former_target_keys: Vec<SqlValue>,
    new_target_keys: Option<Vec<SqlValue>>,
    receipt: CommitReceipt,
    supersession: Supersession,
}

impl std::fmt::Debug for RelationTransition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelationTransition")
            .field("source_entity", &self.source_entity)
            .field("relation", &self.relation)
            .field("target_entity", &self.target_entity)
            .field("committed", &self.is_committed())
            .finish_non_exhaustive()
    }
}

/// The parts of one transition, issued only by a transaction.
#[cfg_attr(
    not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
    allow(dead_code)
)]
pub(crate) struct RelationTransitionParts {
    pub(crate) source_entity: &'static str,
    pub(crate) source_policy_key: Option<&'static str>,
    pub(crate) relation: &'static str,
    pub(crate) target_entity: &'static str,
    pub(crate) target_policy_key: Option<&'static str>,
    pub(crate) source_keys: Vec<SqlValue>,
    pub(crate) former_tuple: Vec<SqlValue>,
    pub(crate) new_tuple: Option<Vec<SqlValue>>,
    pub(crate) former_target_keys: Vec<SqlValue>,
    pub(crate) new_target_keys: Option<Vec<SqlValue>>,
}

impl RelationTransition {
    #[cfg_attr(
        not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")),
        allow(dead_code)
    )]
    pub(crate) fn issue(
        parts: RelationTransitionParts,
        receipt: CommitReceipt,
        supersession: Supersession,
    ) -> Self {
        let RelationTransitionParts {
            source_entity,
            source_policy_key,
            relation,
            target_entity,
            target_policy_key,
            source_keys,
            former_tuple,
            new_tuple,
            former_target_keys,
            new_target_keys,
        } = parts;
        Self {
            source_entity,
            source_policy_key,
            relation,
            target_entity,
            target_policy_key,
            source_keys,
            former_tuple,
            new_tuple,
            former_target_keys,
            new_target_keys,
            receipt,
            supersession,
        }
    }

    /// The source entity whose row changed its relation tuple.
    pub fn source_entity(&self) -> &'static str {
        self.source_entity
    }

    /// The source entity's declared read policy key, or `None`.
    pub fn source_policy_key(&self) -> Option<&'static str> {
        self.source_policy_key
    }

    /// The GraphQL name of the source's relation field.
    pub fn relation(&self) -> &'static str {
        self.relation
    }

    /// The relation's target entity.
    pub fn target_entity(&self) -> &'static str {
        self.target_entity
    }

    /// The target entity's declared read policy key, or `None`.
    pub fn target_policy_key(&self) -> Option<&'static str> {
        self.target_policy_key
    }

    /// The source row's complete primary key, in declared key order.
    pub fn source_keys(&self) -> &[SqlValue] {
        &self.source_keys
    }

    /// The relation's mapped source values the transaction found before its
    /// first change of this relation, so never an intermediate value it wrote.
    pub fn former_tuple(&self) -> &[SqlValue] {
        &self.former_tuple
    }

    /// The relation's mapped source values the transaction committed, or
    /// `None` when the source no longer references a target (a mapped value is
    /// null, or a conditional relation's `source_condition` no longer matches).
    /// Intermediate values written earlier in the same transaction never appear
    /// here.
    pub fn new_tuple(&self) -> Option<&[SqlValue]> {
        self.new_tuple.as_deref()
    }

    /// The former target's complete primary key, in declared key order.
    pub fn former_target_keys(&self) -> &[SqlValue] {
        &self.former_target_keys
    }

    /// The new target's complete primary key, or `None` when the new tuple
    /// does not identify exactly one existing matching target: the source
    /// references no target, no row matching the relation's `target_condition`
    /// holds the new tuple, or (for a relation whose target fields are not
    /// unique) more than one matching row does.
    pub fn new_target_keys(&self) -> Option<&[SqlValue]> {
        self.new_target_keys.as_deref()
    }

    /// Whether the transaction that issued this transition has committed, and
    /// this is its net transition for the source row's relation.
    ///
    /// A transition that a later write of the same relation in the same
    /// transaction superseded never counts as committed. Generated
    /// subscriptions release nothing for an uncommitted transition.
    pub fn is_committed(&self) -> bool {
        !self.supersession.superseded() && self.receipt.committed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> RelationTransitionParts {
        RelationTransitionParts {
            source_entity: "Source",
            source_policy_key: None,
            relation: "parent",
            target_entity: "Target",
            target_policy_key: Some("target"),
            source_keys: vec![SqlValue::String("source-key".into())],
            former_tuple: vec![SqlValue::String("former".into())],
            new_tuple: None,
            former_target_keys: vec![SqlValue::String("former".into())],
            new_target_keys: None,
        }
    }

    #[test]
    fn a_transition_is_committed_only_after_its_receipt_is_sealed() {
        let receipt = CommitReceipt::pending();
        let transition =
            RelationTransition::issue(parts(), receipt.clone(), Supersession::pending());
        assert!(!transition.is_committed());
        receipt.seal();
        assert!(transition.is_committed());
        assert_eq!(transition.former_target_keys().len(), 1);
        assert!(transition.new_tuple().is_none());
        assert_eq!(transition.target_policy_key(), Some("target"));
    }

    #[test]
    fn a_superseded_transition_never_counts_as_committed() {
        let receipt = CommitReceipt::pending();
        let supersession = Supersession::pending();
        let transition = RelationTransition::issue(parts(), receipt.clone(), supersession.clone());
        supersession.supersede();
        receipt.seal();
        assert!(!transition.is_committed());
    }

    #[test]
    fn debug_output_redacts_keys_and_tuples() {
        let transition =
            RelationTransition::issue(parts(), CommitReceipt::pending(), Supersession::pending());
        let rendered = format!("{transition:?}");
        assert!(!rendered.contains("source-key"));
        assert!(!rendered.contains("former"));
    }
}
