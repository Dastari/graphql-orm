//! Transactional tool and approval payload pruning for ORM session retention.

mod apply;
mod collect;
mod graph;
mod purge;

pub(super) use purge::purge_tool_and_approval_payloads;
